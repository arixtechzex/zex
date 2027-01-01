# Modules and packages

Every file is a module. A package is a directory of modules with a `zex.toml` that names it. This chapter covers
imports, what other modules can see, the layout of a package, its settings, and dependencies.

## What a file contains

At the top level a file holds declarations: `import`, `const`, `static`, `fc`, `type`, `view type`, `interface`,
`extern` and `test`. They can stand in any order, and a function can use what is declared further down. There are no
statements at the top level, so nothing runs when a module is imported:

```zex modules/no_statements.zex
print("starting")

fc main() {
    print("running")
}
```

```text modules/no_statements.err
error[E0206]: expected a declaration
 --> no_statements.zex:1:1
  |
1 | print("starting")
  | ^^^^^ expected a declaration, found `print`
  = help: statements belong inside a function; the program starts at `fc main()`
error: could not compile: 1 error
```

A program starts at `fc main()`, or at `fc main() !` if it can fail ([Functions](functions.md)). `zex run` and
`zex build` need a `main`; `zex check` and `zex test` don't. In the file where a program starts, a `main` with another
signature is an error.

## Importing

An import has one of three forms:

```text
import a.b.c             the module, used as c.name
import a.b.c as x        the module, used as x.name
import a.b.c.{one, two}  these names, used directly
```

```zex modules/imports.zex
import std.math
import std.math as m
import std.math.{sqrt, pi}

fc main() {
    print(math.sqrt(16.0))
    print(m.sqrt(25.0))
    print(sqrt(36.0))
    print("{pi:.4}")
}
```

prints

```text modules/imports.out
4
5
6
3.1416
```

The first part of the path says where the module comes from:

| Path | Module |
|---|---|
| `std.fs`, `core.fmt` | the standard library; `zex explain E0906` lists its modules |
| `app.models.table` | `src/models/table.zex` of the same package |
| `geo`, `geo.shapes` | `src/lib.zex` and `src/shapes.zex` of the package `geo` |

A single file outside a package can import `std` and `core` only.

A module is reached by the last part of its path or by its `as` name. The whole path isn't an expression:
`app.models.table.OAK` doesn't work in the middle of a function. Single names can't be renamed in the braces.

An imported name belongs to the top level of the file, like the file's own declarations, and has to be different from
them. A local variable may hide it. Two modules can't import each other, directly or through others.

## What others can see

A declaration is private to its module unless it begins with `pub`. The same goes for the parts of a type: a field or
a method without `pub` can be used in the module of the type only. A type with a private field can be used elsewhere,
but only its own module can construct it, even if the field has a default ([Records](records.md)).

`pub import` makes an imported module, or imported names, part of this module's own public names. After
`pub import app.shapes` in `geo`, its users can write `geo.shapes.area(r)`. All three forms of `import` can have `pub`.
After `pub import app.shapes as forms` they write `geo.forms.area(r)`, but in an `import` of their own still the real
name, `import geo.shapes`.

## A package

```text
shop/
  zex.toml        settings
  zex.lock        exact versions of the dependencies, written by zex
  src/
    main.zex      the program, with fc main
    lib.zex       what other packages see, if the package is a library
    bin/tool.zex  another program: zex run --bin tool
    models/table.zex
  tests/          tests that see only what is public
  target/         what was built
```

Only `zex.toml` and `src/` are required. A package with `src/main.zex` is a program, one with `src/lib.zex` is a
library, and one with both is both. Each file in `src/bin/` with a `main` is one more program, which
`zex run --bin name` runs. `zex new shop` creates a package, and `zex new geo --lib` a library.

Commands take the directory of a package, and use the current one if there is none: `zex run shop`, or `zex run` in
`shop`.

### A library

What a library offers starts at `src/lib.zex`. Other packages see the public names of that module, and the modules it
publishes with `pub import`. The rest stays inside, `pub` or not. This is a library with three modules:

```toml modules/geo/zex.toml
[package]
name = "geo"
version = "1.2.0"
zex = "0.2"
description = "Shapes and their areas"
license = "MIT"
```

```zex modules/geo/src/lib.zex
import app.rounding
pub import app.shapes

pub fc describe(s: shapes.Rect): str {
    "{s.width} x {s.height}, about {rounding.to_tens(shapes.area(s))}"
}

test "describe rounds the area" {
    assert_eq(describe(shapes.Rect(width: 7, height: 6)), "7 x 6, about 40")
}
```

```zex modules/geo/src/shapes.zex
pub type Rect {
    pub width: int
    pub height: int
}

pub fc area(r: Rect): int { r.width * r.height }
```

```zex modules/geo/src/rounding.zex
pub fc to_tens(n: int): int { (n + 5) / 10 * 10 }
```

`shapes` is published and `rounding` isn't. `zex test geo` runs the test in `lib.zex`:

```text modules/geo.test
ok    lib :: describe rounds the area (0ms)
1 passed, 0 failed, 0 skipped
```

### A program that uses it

```toml modules/shop/zex.toml
[package]
name = "shop"
version = "0.1.0"
zex = "0.2"

[dependencies]
geo = { path = "../geo" }
```

```zex modules/shop/src/models/table.zex
import geo.shapes

pub const OAK = "oak"

pub type Table {
    pub wood: str
    pub top: shapes.Rect

    pub fc price(self): int { shapes.area(self.top) * rate(self.wood) }
}

fc rate(wood: str): int { if wood == OAK { 3 } else { 2 } }

test "oak costs more" {
    assert(rate(OAK) > rate("pine"))
}
```

```zex modules/shop/src/main.zex
import geo
import geo.shapes.{Rect}

import app.models.table.{Table, OAK}

fc main() {
    fix t = Table(wood: OAK, top: Rect(width: 180, height: 90))
    print("{t.wood}: {geo.describe(t.top)}")
    print(t.price())
}
```

`zex run shop` prints

```text modules/shop.out
oak: 180 x 90, about 16200
48600
```

If the main file imports `geo.rounding` instead, it is refused:

```toml modules/hidden_module/zex.toml
[package]
name = "hidden_module"
version = "0.1.0"
zex = "0.2"

[dependencies]
geo = { path = "../geo" }
```

```zex modules/hidden_module/src/main.zex
import geo.rounding

fc main() {
    print(rounding.to_tens(47))
}
```

```text modules/hidden_module.err
error[E0306]: private item
 --> hidden_module/src/main.zex:1:8
  |
1 | import geo.rounding
  |        ^^^^^^^^^^^^ `geo.rounding` is not a public module
  = help: `src/lib.zex` publishes it with `pub import app.rounding`
error: could not compile: 1 error
```

### Tests of a package

`zex test` runs the test blocks in `src/` and the files in `tests/`. A file in `tests/` isn't part of `app`: it imports
the package by its name. If the package has a `src/lib.zex`, the file sees what other packages see. If not, it sees
the public names of every module:

```zex modules/shop/tests/prices.zex
import geo.shapes.{Rect}
import shop.models.table.{Table}

test "a small table" {
    fix t = Table(wood: "pine", top: Rect(width: 10, height: 5))
    assert_eq(t.price(), 100)
}
```

`zex test shop` prints this, except that the times differ. The tests of dependencies don't run:

```text modules/shop.test
ok    models.table :: oak costs more (1ms)
ok    tests.prices :: a small table (0ms)
2 passed, 0 failed, 0 skipped
```

[Tests](tests.md) has the rest.

### Which modules are checked

`zex run`, `zex build` and `zex check` start from the program or the library and follow its imports. A file in `src/`
that nothing imports isn't looked at, so a mistake in it goes unnoticed. `zex test` compiles every file in `src/` and
`tests/`.

## `zex.toml`

The file is TOML. A table or key that doesn't exist is an error, so a typing mistake can't silently turn a setting off.

**`[package]`** is required.

| Key | Meaning |
|---|---|
| `name` | Required. 1 to 64 lower-case letters, digits and `_`, starting with a letter; not `app`, `std`, `core`, `build` or `alloc` |
| `version` | Three numbers, such as `"1.2.0"` |
| `zex` | The oldest version of the language that the package accepts, as two numbers. Zex 0.2.0 is version `"0.2"` of the language, so a higher number is refused |
| `description`, `license` | Text for people |
| `tier` | How much of the library the package may use: `"core"`, `"alloc"` or `"std"`, which is the default |
| `unsafe` | `"allow"`, or `"deny"` to refuse `unsafe` in all files of the package ([Unsafe code and C](unsafe.md)) |
| `panic` | `"unwind"`, or `"abort"` to end the program at a panic without cleaning up ([Optional values and errors](errors.md)) |
| `const_steps` | Accepted, but nothing uses it: Zex 0.2.0 doesn't run functions while compiling |

**`[dependencies]`** and **`[dev-dependencies]`** are described below, `[features]` after them.

**`[runtime]`** sets up the threads and stacks of [tasks](tasks.md): `workers`, `blocking_threads`, `stack` and
`exit_grace`.

**`[link]`** names C libraries and C sources, with `libs`, `c_sources` and `c_include` ([Unsafe code and C](unsafe.md)).

**`[bundle]`** describes the app that `zex bundle` makes on macOS.

Some tables are read but do nothing in Zex 0.2.0: `[ui]`, `[deploy.cpanel]`, `[deploy.ssh]` and `[target.<name>]`.
`[workspace]`, for several packages in one repository, is refused.

A package has no build script. Nothing in a dependency runs when it is fetched or built. When your program runs, the
code of a dependency can do whatever your own code can: there is no sandbox.

## Dependencies

A dependency comes from a directory or from a git repository:

```toml
[dependencies]
geo = { path = "../geo" }
markdown = { git = "https://example.com/zex/markdown", tag = "v1.4.0" }
charts = { git = "https://example.com/zex/charts", rev = "<the full id of a commit>", features = ["svg"] }

[dev-dependencies]
fake_data = { git = "https://example.com/zex/fake_data", tag = "v0.2.0" }
```

- The name on the left must be the `name` of the package.
- `git` needs either a `tag`, which is `v` and the `version` of the package, or a `rev`. A branch isn't accepted, since
  it wouldn't give the same code at every build. The address is `https://…`, `ssh://…` or `user@host:path`, without a
  password.
- `[dev-dependencies]` are for the files in `tests/` and nowhere else.
- A package sees only its own dependencies. What a dependency depends on has to be named to be imported.

Zex has no central registry of packages.

### Versions

If two packages ask for the same package with the same first number, the build uses the higher of the versions asked
for, never a newer one. If the first numbers differ, both versions are in the program, and their types are different
types. Asking for the same package from two addresses is an error.

### `zex.lock`

`zex.lock` records the commit and a SHA-256 hash of every package from git. Keep it in your repository. `zex add`,
`remove`, `update` and `vendor` write it. Every other command uses exactly the versions in it and stops if the content
of a package doesn't match its hash. It also records which packages use `unsafe`, `extern` or C sources. `zex add`,
`remove` and `update` stop when a package in it starts to use one of them, unless you pass `--allow <name>`.

| Command | What it does |
|---|---|
| `zex add <address>` | Adds a package at its newest tag, or at `--tag` or `--rev`. Also `--dev`, `--features a,b`, `--hash sha256:…` |
| `zex add --path <dir>` | Adds a package from a directory |
| `zex remove <name>` | Removes one |
| `zex update [name]` | Moves to the newest tag with the same first number |
| `zex vendor` | Copies all packages to `vendor/`; from then on builds use only that |
| `--locked` | For `run`, `check`, `test` and `build`: also stop if `zex.lock` has more than is needed |
| `--offline` | For the same commands: never use the network |

## Features

A feature is a switch of a package, listed in `[features]` with the features or optional dependencies it turns on.
`default` lists those that are on unless something else is said. Code asks with `build.feature("name")` in a `const if`
or an `@if` ([At compile time](compile-time.md)):

```toml modules/report/zex.toml
[package]
name = "report"
version = "0.1.0"
zex = "0.2"

[features]
default = ["colour"]
colour = []
metrics = []
```

```zex modules/report/src/main.zex
fc main() {
    const if build.feature("colour") { print("in colour") } else { print("plain") }
    const if build.feature("metrics") { print("with metrics") } else { print("no metrics") }
}
```

```text modules/report.out
in colour
no metrics
```

Asking for a feature that isn't in `[features]` is an error (E0437), so a mistyped name is found.

A package that depends on this one turns on more with `features = ["metrics"]`. If several packages do, the result is
all of them together, plus `default`. `metrics = ["dep:statsd"]` makes a feature bring in a dependency that has
`optional = true`, and `["charts/svg"]` turns on a feature of a dependency. While such a dependency is off, importing it
is an error (E1119), so put `@if(build.feature("metrics"))` before the `import` ([At compile time](compile-time.md)). No
command line option turns on a feature of the package you build: change `default` for that.

## What the compiler refuses

| Code | When |
|---|---|
| [E0206](../ERRORS.md#e0206-expected-a-declaration) | A statement, or anything else that isn't a declaration, at the top level of a file |
| [E0303](../ERRORS.md#e0303-name-defined-more-than-once) | Two declarations or imports give the same name |
| [E0304](../ERRORS.md#e0304-module-not-found) | `import app.x` and there is no `src/x.zex` |
| [E0305](../ERRORS.md#e0305-circular-import) | Modules import each other in a circle |
| [E0306](../ERRORS.md#e0306-private-item) | A name, field, method or module that isn't public |
| [E0307](../ERRORS.md#e0307-module-has-no-such-item) | The module has no such name |
| [E0308](../ERRORS.md#e0308-app-import-outside-a-package) | `app` in a file that isn't in the `src/` of a package |
| [E0309](../ERRORS.md#e0309-missing-or-invalid-main) | No `main`, or one with parameters or a result |
| [E0750](../ERRORS.md#e0750-above-the-tier-of-the-package) | Something from the library that is above the `tier` of the package |
| [E0906](../ERRORS.md#e0906-module-not-available) | A module of the library that this version doesn't have |
| [E1001](../ERRORS.md#e1001-zextoml-cannot-be-read) | `zex.toml` can't be read |
| [E1002](../ERRORS.md#e1002-unknown-key-in-zextoml) | A key or table that doesn't exist |
| [E1003](../ERRORS.md#e1003-wrong-value-in-zextoml) | A value that doesn't fit its key, or a required key is missing |
| [E1004](../ERRORS.md#e1004-part-of-zextoml-that-is-not-supported-yet) | `[workspace]` |
| [E1103](../ERRORS.md#e1103-two-sources-for-one-package) | Two addresses, or two commits, for one package |
| [E1104](../ERRORS.md#e1104-tag-does-not-fit-the-version) | A tag that isn't `v` and the version of the package |
| [E1105](../ERRORS.md#e1105-content-of-a-package-has-changed) | The content of a package no longer matches its hash |
| [E1106](../ERRORS.md#e1106-zexlock-does-not-fit-zextoml) | `zex.toml` asks for something that `zex.lock` doesn't have |
| [E1107](../ERRORS.md#e1107-zexlock-has-more-than-is-needed) | With `--locked`: `zex.lock` has more than is needed |
| [E1108](../ERRORS.md#e1108-files-of-a-package-not-accepted) | A package has files or names that aren't accepted, such as links |
| [E1109](../ERRORS.md#e1109-package-is-too-large) | A package is larger than 200 MB (see `--max-size`) |
| [E1110](../ERRORS.md#e1110-git-failed) | `git` failed |
| [E1111](../ERRORS.md#e1111-package-is-not-at-hand) | A package isn't on this machine and `--offline` forbids fetching it |
| [E1112](../ERRORS.md#e1112-package-of-a-higher-tier) | A dependency of a higher `tier` |
| [E1113](../ERRORS.md#e1113-package-can-do-more-than-before) | A package uses `unsafe`, `extern` or C and didn't before |
| [E1114](../ERRORS.md#e1114-zexlock-cannot-be-read) | `zex.lock` can't be read |
| [E1115](../ERRORS.md#e1115-packages-need-each-other) | Packages need each other in a circle |
| [E1116](../ERRORS.md#e1116-no-package-there) | The address or directory has no package, or it is no library |
| [E1117](../ERRORS.md#e1117-no-such-tag-or-commit) | No such tag or commit |
| [E1118](../ERRORS.md#e1118-package-has-no-such-feature) | A package has no such feature |
| [E1119](../ERRORS.md#e1119-import-of-a-package-that-is-not-asked-for) | An import of a package that isn't a dependency |
| [E1129](../ERRORS.md#e1129-address-of-a-package-not-accepted) | An address in a form that isn't accepted |
| [E1130](../ERRORS.md#e1130-package-has-another-name) | A package has another name than the one it is asked for by |
