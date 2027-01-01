# Tests

A test is a named block in any source file. `zex test` runs the tests and reports what failed. This chapter covers how
to write tests, how to run them, and the module `std.test`.

## Test blocks

```text
test "name" { ... }
```

A test block stands at the top level of a file, next to the code it tests, and can use everything in its module,
`pub` or not. It isn't part of the program: `zex run` and `zex build` check it but leave it out.

```zex tests/basket.zex
import std.test

type Basket {
    items: [int] = []

    fc add(mut self, price: int) ! {
        if price < 0 { fail error("a price cannot be {price}") }
        self.items.push(price)
    }

    fc total(self): int { self.items.fold(0, fc(sum, p) { sum + p }) }
}

fc main() {
    print("run me with `zex test`")
}

test "the total is the sum of the prices" {
    var b = Basket()
    try b.add(300)
    try b.add(200)
    assert_eq(b.total(), 500)
}

test "a negative price is refused" {
    var b = Basket()
    fix e = test.expect_fail(b.add(-5))
    assert_eq(e.message(), "a price cannot be -5")
    assert_eq(b.total(), 0)
}

@skip("needs the shop's server")
test "prices come from the server" {
    test.fail("not written yet")
}
```

`zex test basket.zex` prints a line for each test, with the module, the name and the time it took:

```text tests/basket.test
ok    basket :: the total is the sum of the prices (0ms)
ok    basket :: a negative price is refused (0ms)
skip  basket :: prices come from the server (needs the shop's server)
2 passed, 0 failed, 1 skipped
```

The body works like a function that can fail, so it can use `try`, `fail` and `return`. A test passes if it reaches its
end. It fails if it ends with an error or panics; `assert` and `assert_eq` panic. After a failure the other tests still
run.

```zex tests/failing.zex
type Point {
    x: int
    y: int
}

test "two values that differ" {
    assert_eq(Point(x: 1, y: 2), Point(x: 1, y: 3))
}

test "a condition with a message" {
    fix stock = 0
    assert(stock > 0, "nothing left in stock")
}

test "an error from try" {
    fix n = try "twelve".to_int()
    assert_eq(n, 12)
}

test "a panic" {
    fix xs = [1, 2, 3]
    print(xs[3])
}

test "still runs" {
    assert(true)
}
```

```text tests/failing.fails
FAIL  failing :: two values that differ
      assertion failed: Point(x: 1, y: 2) != Point(x: 1, y: 3)
      at failing.zex:7:5
FAIL  failing :: a condition with a message
      assertion failed: nothing left in stock
      at failing.zex:12:5
FAIL  failing :: an error from try
      invalid integer: "twelve"
      at failing.zex:15:6
FAIL  failing :: a panic
      index out of range: index 3, length 3
      at failing.zex:22:11
ok    failing :: still runs (0ms)
1 passed, 4 failed, 0 skipped
```

`assert_eq(a, b)` shows both values. `assert(condition, "message")` shows the message, or only `assertion failed` if
there is none. Both need no import and work outside tests too ([Built-in functions and methods](builtins.md)).

The name is a plain string without `{…}`, and two tests of a module can't have the same name. Only `zex test` notices
the second mistake:

```zex tests/same_name.zex
test "adds" {
    assert_eq(1 + 1, 2)
}

test "adds" {
    assert_eq(2 + 2, 4)
}
```

```text tests/same_name.fails
error[E0303]: name defined more than once
 --> same_name.zex:5:6
  |
5 | test "adds" {
  |      ^^^^^^ test "adds" is defined more than once in this module
error: could not compile: 1 error
```

## Skipping a test

`@skip` before a test keeps it from running, and `@skip("reason")` prints why. The test is still compiled, and it is
counted at the end. There is an example in `basket.zex` above.

## Running tests

| Command | Tests that run |
|---|---|
| `zex test` | All tests of the package in the current directory |
| `zex test shop` | All tests of the package in `shop` |
| `zex test price` | In the current package, those with `price` in their name |
| `zex test src/cart.zex` | Those in this file |
| `zex test --interp ...` | The same, but the tests are interpreted, not built |

The filter is part of a test's name, with capital and small letters as they are. The name of a directory is always taken
for a package.

In a package these are the test blocks in `src/` and `tests/`; [Modules and packages](modules.md) explains the
difference between the two. Tests run one after the other, module by module, in the order in which they are written.
What a test prints appears before its result.

The exit code is 0 if nothing failed, 1 if a test failed, and 2 if the program doesn't compile. If no test matches,
the last line says `0 passed, 0 failed, 0 skipped` and the exit code is 0.

## Code for tests only

`build.test` is true under `zex test`. With `@if(build.test)` a function exists for tests only, so it can't end up in
the program by mistake ([At compile time](compile-time.md)). The next example has one.

## `std.test`

| Function | What it does |
|---|---|
| `test.expect_fail(r)` | Takes a result of type `T!` and returns its error. If it is a value instead, the test fails |
| `test.expect_panic(f)` | Calls `f`, a function without parameters or result, and returns the message of its panic. If there is none, the test fails |
| `test.fail(message)` | Makes the test fail |
| `test.temp_dir()` | Lends the path of a new empty directory, for a `with` block. The directory and what is in it are removed at the end of the block |
| `test.measure(f)` | Runs `f` for about a fifth of a second and prints the time and the memory that one run takes |
| `test.allow_pinned()` | Allows this test to leave an arena behind that is still in use ([Sharing and allocation](sharing.md)) |

```zex tests/helpers.zex
import std.fs
import std.test

@if(build.test)
fc sample(): [int] { [4, 8, 15] }

fc third(xs: [int]): int { xs[2] }

test "the third of the sample" {
    assert_eq(third(sample()), 15)
}

test "two numbers have no third" {
    fix message = test.expect_panic(fc() { print(third([1, 2])) })
    assert_eq(message, "index out of range: index 2, length 2")
}

test "a file in a directory of its own" {
    with dir = test.temp_dir() {
        fix path = "{dir}/note.txt"
        try fs.write_str(path, "hello")
        assert_eq(try fs.read_str(path), "hello")
    }
}
```

```text tests/helpers.test
ok    helpers :: the third of the sample (0ms)
ok    helpers :: two numbers have no third (0ms)
ok    helpers :: a file in a directory of its own (1ms)
3 passed, 0 failed, 0 skipped
```

## Memory that isn't freed

A test also fails if memory that it allocated is still in use at its end. In code without `unsafe` that means a circle
of `shared` values, which keep each other alive, or a task that the test started and didn't wait for. This is a circle:

```zex tests/leak.zex
type Person {
    name: str
    friend: Cell<(shared Person)?>
}

test "a friend of oneself" {
    fix ann = shared Person(name: "Ann", friend: Cell(none))
    ann.friend.set(ann)
}
```

```text tests/leak.fails
FAIL  leak :: a friend of oneself
      memory is still in use at the end of the test: 1 block
        1 block, 56 bytes, made at leak.zex:7
      at leak.zex:6:6
0 passed, 1 failed, 0 skipped
```

[Sharing and allocation](sharing.md) shows how `weak` breaks such a circle.

## What the compiler refuses

| Code | When |
|---|---|
| [E0213](../ERRORS.md#e0213-invalid-test-name) | The name of a test has a `{…}` in it |

`@skip` in a wrong place, or twice, is E0744 in [At compile time](compile-time.md). Two tests with one name are E0303
in [Modules and packages](modules.md).
