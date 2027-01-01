# Zex

Zex is a compiled language for command-line tools and servers that you can use like a scripting language.

Write one file, run it, change it, run it again; every run is native code. The compiler makes you deal with missing
values and errors where they occur, checks ownership instead of leaving memory to a garbage collector, and never asks
for a lifetime annotation. When a tool is finished, it is one executable.

Documentation and guides in several languages: [zex-lang.com](https://zex-lang.com)

Zex 0.2.0 is a preview: the language can still change and it has known limits
([release notes](docs/RELEASE-0.x.md)), so do not use it where a bug costs money, data or safety.

## Edit and run

A program is a file with a `main`. There is no project to set up before you start. This is `top.zex`, which finds
repeated words:

```zex
import std.io

fc main() {
    var counts: {str: int} = {}
    loop {
        fix line = io.read_line() else break
        loop word in line.split(" ") { counts[word] = (counts.get(word) else 0) + 1 }
    }
    loop (word, n) in counts { if n > 1 { print("{word}: {n}") } }
}
```
```bash
echo "to be or not to be" | zex run top.zex
```
```text
to: 2
be: 2
```

`zex run` goes through C to native code. `zex build --release top.zex` makes an optimized executable from the same file.

## No null

A value that may be missing has the type `T?`, and `else` says what to do without it. Data that comes in several forms
is a choice type, and `match` has to cover every form: add a `Banned` role and the compiler points at the `match` that
does not handle it.

```zex
type Role {
    | Guest
    | Member(since: int)
}

fc label(role: Role): str {
    match role {
        Guest -> "guest"
        Member(since) -> "member since {since}"
    }
}

fc main() {
    fix users = {"ann": Role.Member(since: 2024)}
    print(label(users.get("ann") else Role.Guest))
    print(label(users.get("bob") else Role.Guest))
}
```
```text
member since 2024
guest
```

## Errors are values

A function that can fail returns `T!`. `try` hands the error to the caller, `else` handles it on the spot, and ignoring
it does not compile. There are no exceptions. Here `port.txt` holds `8080`, `typo.txt` holds `80a80`, and the third file
does not exist:

```zex
import std.fs

fc read_port(path: str): int! {
    fix text = try fs.read_str(path)
    try text.trim().to_int()
}

fc main() {
    loop path in ["port.txt", "typo.txt", "missing.txt"] {
        fix port = read_port(path) else {
            print(err.message())
            continue
        }
        print("port {port}")
    }
}
```
```text
port 8080
invalid integer: "80a80"
cannot read "missing.txt": no such file
```

## Types that carry rules

Put the rule in the type once, and every function that takes a `Port` can rely on it. A constant that breaks the rule is
a compile error, so `listen(70000)` does not build; a value that arrives at run time goes through `check`.

```zex
type Port = int where 1..=65535

fc listen(port: Port) { print("listening on {port}") }

fc main() {
    listen(8080)
    fix port = Port.check(70000) else {
        print(err.message())
        return
    }
    listen(port)
}
```
```text
listening on 8080
Port: 70000 violates 1..=65535
```

## Ownership without a garbage collector

Every value has one owner and is freed when that owner goes out of scope. A function borrows its arguments unless it
says otherwise: `mut` to change one, `own` to take it over, and the call says so too. The compiler rejects use after a
move and conflicting borrows. Here `names` has been given away before the last line:

```zex
fc add(mut names: [str], name: str) { names.push(name) }

fc archive(own names: [str]) { print("archived {names.len()} names") }

fc main() {
    var names = ["Ann"]
    add(mut names, "Bob")
    archive(own names)
    print(names.len())
}
```
```text
error[E0701]: use of a moved value
 --> own.zex:9:11
  |
9 |     print(names.len())
  |           ^^^^^ `names` is used after its value was moved
  = note: `names` is moved at own.zex:8:17
  = help: give `names` a new value first, or move `names.clone()` instead
error: could not compile: 1 error
```

## Tasks

`spawn` starts a task and `group` waits for the ones started inside it, so none of them outlives the block. An ordinary
function can run as a task; there is no separate `async` kind. Leaving a group early cancels what is still running, and
`time.timeout` puts a time limit on a function:

```zex
import std.time

fc fetch(name: str, delay: Duration): str {
    time.sleep(delay)
    "{name} ready"
}

fc both(): str! {
    group {
        fix a = spawn fetch("users", 20ms)
        fix b = spawn fetch("orders", 30ms)
        "{try a.wait()}, {try b.wait()}"
    }
}

fc main() {
    print(both() else err.message())
    print(time.timeout(5ms, both) else err.message())
}
```
```text
users ready, orders ready
timed out
```

## Overflow stops the program

Integer arithmetic that does not fit is not wrapped silently, in debug or in release builds:

```zex
fc main() {
    var n = 9_223_372_036_854_775_807
    loop _ in 0..1 { n += 1 }
    print(n)
}
```
```text
panic: integer overflow
  at over.zex:3:22
```

## Tools in the box

Tests live next to the code they test, and `zex test` runs them:

```zex
fc slug(title: str): str { title.to_lower().split(" ").join("-") }

test "spaces become dashes" {
    assert_eq(slug("Hello Zex World"), "hello-zex-world")
}
```
```text
ok    slug :: spaces become dashes (0ms)
1 passed, 0 failed, 0 skipped
```

The same `zex` command formats code (`zex fmt`), explains error codes (`zex explain E0701`), fetches packages from git
and locks their versions (`zex add`), writes bindings from a C header (`zex bindgen`), and is the language server for
your editor (`zex lsp`).

The standard library covers files, processes, time zones, TCP and Unix sockets, HTTP/1.1 messages and routing, JSON,
TOML, CSV, regular expressions, gzip, decimal numbers and command-line arguments. `zex explain E0906` lists the modules.
[What is not in 0.2.0 yet](docs/RELEASE-0.x.md#what-is-not-in-it) is in the release notes.

## Install

Archives for macOS on Apple silicon (`macos-arm64`) and Linux on x86-64 (`linux-x64`) are on the
[Releases page](https://github.com/arixtechzex/zex/releases). Download the `.tar.gz` and its `.sha256`, then run this
(on Linux, with `sha256sum -c` in place of `shasum -a 256 -c`):

```bash
shasum -a 256 -c zex-*.tar.gz.sha256 && tar -xzf zex-*.tar.gz
export PATH="$(cd zex-*/ && pwd):$PATH"
zex doctor
```

- You need a C compiler, clang or gcc; `zex doctor` checks for one. Without it, `zex run --interp` runs programs that do
  not use `unsafe`, `extern` or certain parts of the standard library.
- macOS blocks a copy downloaded with a browser, because the build is not signed with Apple. If you trust the source and
  the checksum matched, run `xattr -dr com.apple.quarantine zex-*/`.
- Linux needs glibc 2.34 at most, by the symbols the programs ask for. The package was built and run on Ubuntu 24.04; it was
  not run on Ubuntu 22.04.
- Linux ARM64 has no package. Building 0.2.0 takes a released `zex`, and the only way to one there is to build 0.1.0 from
  its source, with Rust; going on from that to 0.2.0 was not tried. Intel Macs are untested, and Windows is not
  supported yet.

## First steps

`zex new hello` creates a package with a `zex.toml` and a `src/main.zex`; `zex run` inside it builds and starts it.
[Getting started](docs/GETTING-STARTED.md) is the tutorial and shows how to keep `zex` on your `PATH`.
[examples/](examples) has programs to read and change: small command-line tools, a TCP echo server, a wrapper around
SQLite. [docs/ERRORS.md](docs/ERRORS.md) explains every error code, and `zex help` lists every command.

## Editor

The VS Code extension in [editors/vscode](editors/vscode) has highlighting, snippets, and completion, hover, rename and
diagnostics from `zex lsp`. It passes its automated tests but has not been tried by hand.

## Building from source

Zex is written in Zex, so you need a released Zex to build it, and a C compiler; there are no other libraries to install.

```bash
git clone https://github.com/arixtechzex/zex
cd zex
bash selfhost/build.sh "$(command -v zex)" --release --whole
./selfhost/cmd/whole/target/release/zex run examples/hello.zex
```

It takes about 2 GB of memory. `tools/package.sh "$(command -v zex)"` builds a release archive for your machine.
[selfhost/README.md](selfhost/README.md) says how the compiler is tested, and how it builds itself again byte for byte.

## Repository layout

- `selfhost/`: the compiler, the interpreter, the language server and the `zex` command, in Zex; see
  [selfhost/README.md](selfhost/README.md)
- `lib/`: the standard library, in Zex
- `runtime/`: the C code that is part of every compiled program
- `tests/`: the language test suite
- `examples/`: example programs and packages
- `editors/`: the VS Code extension
- `tools/`: packaging and test scripts

Section numbers in source comments (`§n`, `spec §n`) refer to the language specification, which is not published yet.

## License

MIT, with an additional permission: programs you build with Zex may be distributed without its copyright notice. See
[LICENSE](LICENSE).
