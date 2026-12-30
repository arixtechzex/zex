// The scopes that each piece of Zex must get.
// An expectation is [text, scope]: the token whose trimmed text is `text`
// (`text#2` for the second such token) has a scope that starts with `scope`.
// `!scope` means that it has no such scope; "" means that it has no scope at all.

"use strict";

const CORE = [
  "as", "break", "const", "continue", "defer", "else", "fail", "false", "fc",
  "fix", "if", "import", "in", "interface", "loop", "match", "mut", "none",
  "own", "pub", "return", "self", "true", "try", "type", "var", "where",
];
const LATER = ["extern", "shared", "spawn", "static", "unsafe", "weak", "with", "yield"];
const PRIMITIVE = [
  "int", "i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64", "usize", "isize",
  "f32", "f64", "bool", "char", "str", "bytes", "void", "never",
];
const LIBRARY_TYPES = ["Duration", "Size", "List", "Map", "Set", "Range", "Seq", "Lend", "Error", "Cell"];
/** Not part of the language. The compiler knows them only to suggest the right spelling. */
const OLD = ["fn", "let", "=>"];
const KEYWORDISH = /^(keyword|storage|constant\.language|variable\.language)\./;

const cases = [];

for (const kw of [...CORE, ...LATER]) {
  cases.push({ name: `keyword ${kw}`, src: kw, all: [kw, KEYWORDISH] });
}
for (const old of OLD) {
  cases.push({ name: `old spelling ${old}`, src: `x ${old} y`, expect: [[old, "invalid.illegal.old-spelling"], ["x", ""], ["y", ""]] });
}
for (const t of PRIMITIVE) {
  cases.push({ name: `type ${t}`, src: `fix x: ${t} = y`, expect: [[t, "support.type.primitive"]] });
}
for (const t of LIBRARY_TYPES) {
  cases.push({ name: `type ${t}`, src: `fix x: ${t}<int> = y`, expect: [[t, "support.type"], ["int", "support.type.primitive"]] });
}

cases.push(
  // Words that are keywords only in certain places, and names everywhere else.
  {
    name: "context words as names",
    src: [
      'fix test = "x"', "fix view = 1", "fix group = 2", "fix select = 3",
      "fix after = 4", "fix on = 5", "fix annotation = 6",
      "print(view + group + select + after + on + annotation + test)",
    ].join("\n"),
    expect: [
      ["test", ""], ["view", ""], ["group", ""], ["select", ""], ["after", ""], ["on", ""], ["annotation", ""],
      ["view#2", ""], ["group#2", ""], ["select#2", ""], ["test#2", ""],
    ],
  },
  {
    name: "test block",
    src: '@skip("not yet")\ntest "cộng hai số" {\n    assert_eq(add(2, 3), 5)\n}\nfix e = test.expect_fail(x)',
    expect: [
      ["@", "punctuation.definition.annotation"], ["skip", "entity.name.function.decorator"],
      ["test", "storage.type.test"], ["cộng hai số", "string.quoted.double"],
      ["assert_eq", "support.function.builtin"], ["add", "entity.name.function.call"],
      ["test#2", "!storage"], ["expect_fail", "entity.name.function.call"],
    ],
  },
  {
    name: "view type",
    src: "view type Slice<T> {\n    items: List<T>\n    fc len(self): int { self.end - self.start }\n}",
    expect: [
      ["view", "storage.type.view"], ["type", "storage.type"], ["Slice", "entity.name.type"],
      ["<", "punctuation.definition.generic.begin"], ["T", "entity.name.type"],
      [">", "punctuation.definition.generic.end"], ["len", "entity.name.function"],
      ["-", "keyword.operator.arithmetic"],
    ],
  },
  {
    name: "group, select, after",
    src: [
      "fix r = try group {", "    spawn fetch(a)", "}", "select {",
      "    job = inbox.recv() -> print(job)", "    after 30s -> {", "        print(1)", "    }", "}",
      "loop x in group { }",
    ].join("\n"),
    expect: [
      ["try", "keyword.control"], ["group", "keyword.control"], ["spawn", "keyword.control"],
      ["select", "keyword.control"], ["after", "keyword.control"], ["30", "constant.numeric"],
      ["s", "keyword.other.unit"], ["group#2", ""],
    ],
  },
  {
    name: "annotation declaration",
    src: "pub annotation column(title: str, width: int = 120) on field, type\nannotation Route {",
    expect: [
      ["pub", "storage.modifier"], ["annotation", "storage.type.annotation"],
      ["column", "entity.name.function.decorator"], ["on", "keyword.other.on"],
      ["field", ""], ["120", "constant.numeric"], ["annotation#2", ""], ["Route", "entity.name.type"],
    ],
  },

  // Numbers.
  {
    name: "numbers",
    src: "fix a = [42, 1_000_000, 0xFF, 0x_ff, 0b1010, 0o17, 3.14, 1e9, 2.5e-3, 6E+2]",
    expect: ["42", "1_000_000", "0xFF", "0x_ff", "0b1010", "0o17", "3.14", "1e9", "2.5e-3", "6E+2"].map((n) => [n, "constant.numeric"]),
    none: "invalid",
  },
  {
    name: "numbers with units",
    src: "fix d = [250ns, 10us, 200ms, 5s, 10m, 2h, 7d, 1.5s, 512b, 4kb, 16mb, 2gb, 1tb, 1.5kb, 0kb]",
    expect: [
      ["250", "constant.numeric"], ["ns", "keyword.other.unit"], ["us", "keyword.other.unit"],
      ["ms", "keyword.other.unit"], ["s", "keyword.other.unit"], ["m", "keyword.other.unit"],
      ["h", "keyword.other.unit"], ["d#2", "keyword.other.unit"], ["1.5", "constant.numeric"],
      ["s#2", "keyword.other.unit"], ["b", "keyword.other.unit"], ["kb", "keyword.other.unit"],
      ["mb", "keyword.other.unit"], ["gb", "keyword.other.unit"], ["tb", "keyword.other.unit"],
      ["0", "constant.numeric"], ["kb#3", "keyword.other.unit"],
    ],
    none: "invalid",
  },
  {
    name: "bad numbers",
    src: "fix a = 10kib\nfix b = 0xZZ\nfix c = 1_\nfix d = 5x",
    expect: [["10kib", "invalid.illegal"], ["0xZZ", "invalid.illegal"], ["1_", "invalid.illegal"], ["5x", "invalid.illegal"]],
  },
  {
    name: "ranges, tuple fields, methods on numbers",
    src: "loop i in 0..10 { }\nfix r = 1..=5\nfix p = t.x.0 + t.1\nfix m = 1.max(2)\nfix s = xs[..=b]",
    expect: [
      ["0", "constant.numeric"], ["..", "keyword.operator.range"], ["10", "constant.numeric"],
      ["..=", "keyword.operator.range"], ["0#2", "constant.numeric"], ["1#2", "constant.numeric"],
      ["1#3", "constant.numeric"], ["max", "entity.name.function.call"], ["..=#2", "keyword.operator.range"],
    ],
    none: "invalid",
  },

  // Characters.
  {
    name: "characters",
    src: "fix cs = ['a', '\\n', 'ế', '\\u{1F600}', '\\'', '{']",
    expect: [
      ["a", "string.quoted.single.char"], ["\\n", "constant.character.escape"], ["ế", "string.quoted.single.char"],
      ["\\u{1F600}", "constant.character.escape"], ["\\'", "constant.character.escape"], ["{", "string.quoted.single.char"],
    ],
    none: "invalid",
  },

  // Strings and interpolation.
  {
    name: "interpolation",
    src: 'print("Xin chào {name}, 1 + 1 = {1 + 1}, {f("b", x: 2)} {xs[i]}")',
    expect: [
      ["Xin chào", "string.quoted.double"], ["{", "punctuation.section.interpolation.begin"],
      ["name", "meta.embedded"], ["1", "meta.embedded"], ["1#2", "constant.numeric"],
      ["+", "keyword.operator.arithmetic"], ["f", "entity.name.function.call"],
      ["b", "string.quoted.double"], [":", "punctuation.separator.colon"], [":", "!constant.other.format-spec"],
      ["2", "constant.numeric"], ["i", "meta.embedded"], ["]", "punctuation.section.brackets.end"],
    ],
    none: "invalid",
  },
  {
    name: "format specs",
    src: 'print("{3.14159:.2} {42:05} {"ab":^6} {7:*>4} {255:x} {5:+} {m["k"]:>5}")',
    expect: [
      ["3.14159", "constant.numeric"], [".2", "constant.other.format-spec"], ["05", "constant.other.format-spec"],
      ["ab", "string.quoted.double"], ["^6", "constant.other.format-spec"], ["*>4", "constant.other.format-spec"],
      ["x", "constant.other.format-spec"], ["+", "constant.other.format-spec"], ["k", "string.quoted.double"],
      [">5", "constant.other.format-spec"],
    ],
    none: "invalid",
  },
  {
    name: "escapes",
    src: 'fix s = "JSON: \\{\\"a\\": 1} \\n\\t\\0\\\\ \\u{1F600} } end"\nfix bad = "a \\q b"',
    expect: [
      ["\\{", "constant.character.escape"], ["\\\"", "constant.character.escape"],
      ["a", "!meta.interpolation"], ["\\u{1F600}", "constant.character.escape"],
      ["\\q", "invalid.illegal.escape"],
    ],
  },
  {
    name: "a string ends at the end of its line",
    src: 'fix s = "never closed {x\nfix y = 1\nfix t = "abc\nfc f() {}',
    expect: [["fix#2", "storage.type"], ["y", ""], ["1", "constant.numeric"], ["fc", "storage.type.function"], ["f", "entity.name.function"]],
  },
  {
    name: "raw and C strings",
    src: 'fix a = r"C:\\path\\{no}"\nfix b = c"a\\0b"\nfix c = var"x"',
    expect: [
      ["C:\\path\\{no}", "string.quoted.double.raw"], ["C:\\path\\{no}", "!meta.interpolation"],
      ["\\0", "constant.character.escape"], ["a#2", "string.quoted.double.c"],
      ["var", "storage.type"], ["x", "string.quoted.double"], ["x", "!string.quoted.double.raw"],
    ],
  },
  {
    name: "multi-line strings",
    src: [
      "fix sql = \"\"\"", "    select \"x\" from \"\" users", "    where id = {id}", "    \"\"\"",
      "fix raw = r\"\"\"", "    thô {id} \\n", "    \"\"\"", "load(dir, \"\"\"", "    a = 1", "    \"\"\")", "fix after_it = 2",
    ].join("\n"),
    expect: [
      ["select \"x\" from \"\" users", "string.quoted.triple"], ["id", "meta.embedded"],
      ["thô {id} \\n", "string.quoted.triple.raw"], ["thô {id} \\n", "!meta.interpolation"],
      ["a = 1", "string.quoted.triple"], [")", "punctuation.section.parens"], ["fix#3", "storage.type"],
      ["2", "constant.numeric"],
    ],
    closed: true,
  },

  // Comments.
  {
    name: "comments",
    src: '/// doc\n//// not doc\n// line "x"\n/* a\n b */ fix x = 1\n/* /* */ y\nfix s = "// not a comment"\nfix z = 2',
    expect: [
      ["/// doc", "comment.line.documentation"], ["//// not doc", "comment.line.double-slash"],
      ["//// not doc", "!comment.line.documentation"], ["fix", "storage.type"], ["y", ""],
      ["// not a comment", "string.quoted.double"],
    ],
    closed: true,
  },

  // Annotations.
  {
    name: "annotations",
    src: '@if(build.arch == "aarch64" && build.os == "linux") pub type c_char = u8\n@admin.column("Tên", width: 240)\n@inline fc f() {}\n@repr(c) type P { }',
    expect: [
      ["if", "entity.name.function.decorator"], ["if", "!keyword"], ["build", ""], ["aarch64", "string.quoted.double"],
      ["&&", "keyword.operator.logical"], ["pub", "storage.modifier"], ["c_char", "entity.name.type"],
      ["admin.column", "entity.name.function.decorator"], ["width", ""], ["240", "constant.numeric"],
      ["inline", "entity.name.function.decorator"], ["f", "entity.name.function"], ["repr", "entity.name.function.decorator"],
    ],
  },

  // Declarations, generics, `where`.
  {
    name: "functions and generics",
    src: "pub unsafe fc first<T: Eq + Copy, const N: int>(mut xs: [T; N], own f: fc(mut T) !): T? { xs[0] }",
    expect: [
      ["pub", "storage.modifier"], ["unsafe", "storage.modifier"], ["fc", "storage.type.function"],
      ["first", "entity.name.function"], ["<", "punctuation.definition.generic.begin"], ["T", "entity.name.type"],
      ["Eq", "entity.name.type"], ["+", "keyword.operator"], ["const", "storage.type"], ["N", "variable.other.constant"],
      [">", "punctuation.definition.generic.end"], ["mut", "storage.modifier"], ["own", "storage.modifier"],
      ["fc#2", "storage.type.function"], ["!", "keyword.operator"], [":#4", "punctuation.separator.colon"],
      ["?", "keyword.operator.optional"],
    ],
  },
  {
    name: "types, interfaces, where",
    src: [
      "type Amount = int where 1..=1_000_000", "type BankError: Error {", "    | Insufficient(need: int, have: int)",
      "    | Frozen", "}", "interface Named: Shape { fc name(self): str }",
      "fc f(n: int where it > 0) ! BankError { fail BankError.Frozen }",
      "transfer(mut an, mut binh, 200) else print(\"{err.message()}\")",
    ].join("\n"),
    expect: [
      ["Amount", "entity.name.type"], ["where", "keyword.other.where"], ["BankError", "entity.name.type"],
      ["Error", "support.type"], ["|", "keyword.operator"], ["Insufficient", "entity.name.type"],
      ["Named", "entity.name.type"], ["Shape", "entity.name.type"], ["name", "entity.name.function"],
      ["where#2", "keyword.other.where"], ["it", "variable.language"], ["fail", "keyword.control"],
      ["Frozen#2", "entity.name.type"], ["else", "keyword.control"], ["err", "variable.language"],
      ["message", "entity.name.function.call"],
    ],
  },
  {
    name: "constants, statics, imports",
    src: "const MAX_USERS = 1000\nstatic counter: int = 0\nimport std.io\npub import alloc.list.{append_all}\nprint(MAX_USERS + IO_LIMIT)",
    expect: [
      ["const", "storage.type"], ["MAX_USERS", "variable.other.constant"], ["static", "storage.type"],
      ["counter", "variable.other.static"], ["import", "keyword.control.import"], ["std.io", "entity.name.namespace"],
      ["alloc.list", "entity.name.namespace"], ["append_all", ""], ["MAX_USERS#2", "variable.other.constant"],
      ["IO_LIMIT", "variable.other.constant"],
    ],
  },
  {
    name: "extern",
    src: '@link("sqlite3")\nextern "C" {\n    pub fc open(name: *c_char, ...): c_int\n}\npub type cb = extern fc(*c_void, c_int): c_int',
    expect: [
      ["link", "entity.name.function.decorator"], ["extern", "storage.type"], ["C", "string.quoted.double"],
      ["open", "entity.name.function"], ["*", "keyword.operator"], ["...", "keyword.operator.variadic"],
      ["extern#2", "storage.type"], ["fc#2", "storage.type.function"], ["cb", "entity.name.type"],
    ],
  },
  {
    name: "anonymous functions",
    src: "fix double = fc(x: int): int { x * 2 }\nown fc(): int { count }\nfix evens = nums.filter(fc(n) { n % 2 == 0 })",
    expect: [
      ["double", ""], ["fc", "storage.type.function"], ["own", "storage.modifier"], ["filter", "entity.name.function.call"],
      ["fc#3", "storage.type.function"], ["==", "keyword.operator.comparison"],
    ],
  },

  // Calls.
  {
    name: "calls",
    src: "foo(1)\nx.bar (2)\nfix n = parse<int>(s)\nfix st = Stack<int>.new()\nx.print(1)\nif (a) { }\nloop (k in pending) { }\nfix p = Point(x: 1)",
    expect: [
      ["foo", "entity.name.function.call"], ["bar", "entity.name.function.call"], ["parse", "entity.name.function.call"],
      ["<", "punctuation.definition.generic.begin"], ["Stack", "entity.name.type"], ["new", "entity.name.function.call"],
      ["print", "entity.name.function.call"], ["print", "!support.function"], ["if", "keyword.control"],
      ["loop", "keyword.control"], ["in", "keyword.control"], ["Point", "entity.name.type"],
    ],
  },
  {
    name: "generics and comparisons",
    src: "fix c = a < b\nfix d = a<b && c>d\nfix m: Set<Lend<str, int>> = []\nfix f: Map<fc(int), fc(int): int> = g\nfix s = a << 2",
    expect: [
      ["<", "keyword.operator.comparison"], ["<#2", "keyword.operator.comparison"], [">", "keyword.operator.comparison"],
      ["<#3", "punctuation.definition.generic.begin"], ["<#4", "punctuation.definition.generic.begin"],
      [">#2", "punctuation.definition.generic.end"], [">#3", "punctuation.definition.generic.end"],
      ["fc", "storage.type.function"], [">#4", "punctuation.definition.generic.end"], ["<<", "keyword.operator.bitwise.shift"],
    ],
  },
  {
    name: "the short types [T] and {K: V}",
    src: [
      "fix xs: [Shape] = [Circle(r: 1.0)]", "var counts: {str: int} = {}", "fix deep: {str: [{int: str}]} = {}",
      "fix grid: [f64; 4] = [0.0; 4]", "fix s = Set<{str: [int]}>()", "fix n = parse<{str: int}>(text)",
      "fix m = make<(int, fc(int): str)>(x)", "if a<b { c(x: d>e) }",
    ].join("\n"),
    expect: [
      ["[", "punctuation.section.brackets"], ["Shape", "entity.name.type"], ["{", "punctuation.section.braces"],
      ["str", "support.type.primitive"], ["int", "support.type.primitive"], ["counts", ""], ["Set", "support.type"],
      ["<", "punctuation.definition.generic.begin"], [">", "punctuation.definition.generic.end"],
      ["parse", "entity.name.function.call"], ["<#2", "punctuation.definition.generic.begin"], [">#2", "punctuation.definition.generic.end"],
      ["make", "entity.name.function.call"], ["<#3", "punctuation.definition.generic.begin"], [">#3", "punctuation.definition.generic.end"],
      ["<#4", "keyword.operator.comparison"], [">#4", "keyword.operator.comparison"],
    ],
    none: "invalid",
  },
  {
    name: "results of functions",
    src: [
      "fc f(x: int): int { x }", "fc g() ! { }", "fc h() ! IoError { }", "fc i(): int! { 1 }", "fc j(): Conf ! IoError { c }",
      "fix k: (fc(int))! = f", "fix l = fc(a, b): bool { a < b }",
    ].join("\n"),
    expect: [
      ["f", "entity.name.function"], [":#2", "punctuation.separator.colon"], ["int#2", "support.type.primitive"],
      ["g", "entity.name.function"], ["!", "keyword.operator"], ["IoError", "entity.name.type"], ["!#3", "keyword.operator"],
      ["Conf", "entity.name.type"], ["IoError#2", "entity.name.type"], ["fc#6", "storage.type.function"], ["fc#7", "storage.type.function"],
      ["bool", "support.type.primitive"],
    ],
    none: "invalid",
  },
  {
    name: "fix, with patterns and else",
    src: "fix (a, b) = pair\nfix Point(px, py) = p\nfix line = read() else break\nprefix(1)\nfixed = 2\nfcall(3)",
    expect: [
      ["fix", "storage.type"], ["a", ""], ["fix#2", "storage.type"], ["Point", "entity.name.type"], ["fix#3", "storage.type"],
      ["else", "keyword.control"], ["break", "keyword.control"], ["prefix", "entity.name.function.call"],
      ["fixed", ""], ["fcall", "entity.name.function.call"],
    ],
    none: "invalid",
  },
  {
    name: "arms of match",
    src: 'fix t = match n {\n    0 -> "không"\n    1 | 2 -> "ít"\n    4..=9 -> { f(n) }\n    x if x < 0 -> -x\n    Large(extra, ..) -> return\n    _ -> none\n}',
    expect: [
      ["match", "keyword.control"], ["0", "constant.numeric"], ["->", "keyword.operator.arrow"], ["->#2", "keyword.operator.arrow"],
      ["|", "keyword.operator.bitwise"], ["->#3", "keyword.operator.arrow"], ["if", "keyword.control"],
      ["->#4", "keyword.operator.arrow"], ["-", "keyword.operator.arithmetic"], ["Large", "entity.name.type"], ["return", "keyword.control"],
      ["_", ""], ["->#6", "keyword.operator.arrow"], ["none", "constant.language.none"],
    ],
    none: "invalid",
  },
  {
    name: "a comparison in the guard of an arm, and the arm's ->",
    src: "match n {\n    x if x<lim -> f(x)\n    y if f(y)<lim || y<f(1) -> 2\n}\nfix s = Arr<N - 1>()",
    expect: [
      ["<", "keyword.operator.comparison"], ["->", "keyword.operator.arrow"], ["<#2", "keyword.operator.comparison"],
      ["<#3", "keyword.operator.comparison"], ["->#2", "keyword.operator.arrow"], ["<#4", "punctuation.definition.generic.begin"],
      [">", "punctuation.definition.generic.end"],
    ],
    none: "invalid",
  },
  {
    name: "conditions in parentheses",
    src: "if (x > 3) { a() } else if (y) { b() }\nloop (i < n) { i += 1 }\nmatch (x) { _ -> c() }\nloop (k, v) in m { }\nif(x) { }",
    expect: [
      ["if", "keyword.control"], [">", "keyword.operator.comparison"], ["else", "keyword.control"], ["if#2", "keyword.control"],
      ["loop", "keyword.control"], ["<", "keyword.operator.comparison"], ["match", "keyword.control"], ["loop#2", "keyword.control"],
      ["in", "keyword.control"], ["if#3", "keyword.control"], ["c", "entity.name.function.call"],
    ],
    none: "invalid",
  },
  {
    name: "operators",
    src: "fix a = u?.name\nif x !in xs { }\nn += 1\nm <<= 2\nfix b = !ok || ~bits && z\nmatch v { 0 -> 1, _ -> 2 }\nfix c = x as Circle",
    expect: [
      ["?.", "keyword.operator.optional"], ["!in", "keyword.operator.in"], ["+=", "keyword.operator.assignment.compound"],
      ["<<=", "keyword.operator.assignment.compound"], ["!", "keyword.operator.logical"], ["||", "keyword.operator.logical"],
      ["~", "keyword.operator.bitwise"], ["&&", "keyword.operator.logical"], ["->", "keyword.operator.arrow"],
      ["as", "keyword.operator.as"], ["Circle", "entity.name.type"],
    ],
  },
  {
    name: "labels",
    src: "outer: loop a in xs {\n    loop b in ys {\n        if b == 2 { continue outer }\n        if a == 2 { break outer }\n        break\n    }\n}",
    expect: [["outer", "entity.name.label"], ["outer#2", "entity.name.label"], ["outer#3", "entity.name.label"], ["break#2", "keyword.control"]],
  },
  {
    name: "built-in names",
    src: "fc new(): Self { Self(x: none, y: true, z: false) }\nprint(self.x)\neprint(1)\npanic(\"x\")\nassert(true)\nerror(\"x\")",
    expect: [
      ["Self", "variable.language.self"], ["none", "constant.language.none"], ["true", "constant.language.boolean"],
      ["self", "variable.language.self"], ["print", "support.function.builtin"], ["eprint", "support.function.builtin"],
      ["panic", "support.function.builtin"], ["assert", "support.function.builtin"], ["error", "support.function.builtin"],
    ],
  },
  {
    name: "names that are not ASCII",
    src: "fc tính_tổng(số: int): int { số }\ntype Điểm { x: int }\nfix đ = Điểm(x: 1)",
    expect: [["tính_tổng", "entity.name.function"], ["số", ""], ["Điểm", "entity.name.type"], ["Điểm#2", "entity.name.type"], ["đ", ""]],
  },
);

module.exports = { cases, CORE, LATER, OLD, PRIMITIVE };
