# Getting started with Zex

This is a preview. The syntax and the library may still change between versions, so don't use it for important work
yet.

Building programs takes a C compiler (clang or gcc):

- macOS: install the Command Line Tools with `xcode-select --install`.
- Linux: install your distribution's `gcc` or `clang` package, plus the C development headers:
  `sudo apt install gcc libc6-dev` on Debian and Ubuntu, `sudo dnf install gcc` on Fedora and RHEL.

You can try Zex without one; see section 7.

There are two packages: `macos-arm64` for macOS on Apple silicon, and `linux-x64` for Linux on x86-64. There is none
for Linux on ARM64; build `zex` from source there, following the `README.md` in the source tree.

The macOS package is built for macOS 11 or newer. It was tested on macOS 26.6.2.

The Linux package needs glibc 2.34 or newer, which Ubuntu 22.04, Debian 12 and RHEL 9 have (`ldd --version` prints
yours). That number comes from the symbols `zex` links against. The package was built on Ubuntu 24.04 and passed its
checks there; it was not run on Ubuntu 22.04, Debian 12, RHEL 9 or other systems. It doesn't start on systems that use musl
instead of glibc, such as Alpine.

## 1. Install

`curl -fsSL https://zex-lang.com/install.sh | sh` downloads the package for your machine, checks it against its SHA-256
checksum, unpacks it into `~/.local/share/zex` and links `zex` into `~/.local/bin`, without `sudo`. Read it first:
the script is `tools/install.sh` in the source tree. If `~/.local/bin` isn't on your `PATH`, it prints the line to add.
To remove Zex again, run it with `| sh -s -- --uninstall` at the end instead of `| sh`. That removes the version the script
installs by default; for another one, add `--version 0.2.1` with its number. `zex versions` lists what is there.

Once it is installed, `zex upgrade` goes to the newest version of its line, which is the first two numbers of a version:
from 0.2.1 to a later 0.2, which has repairs only. `zex upgrade --line 0.3` installs another line beside it, and `zex use 0.2`
goes back.

On macOS there is also an installer, a `.pkg` file, with the same programs. Open it and click through. It puts Zex in
`/usr/local/zex` and links `zex` into `/usr/local/bin`, so every new Terminal window finds `zex`. It asks for the
password of an administrator and needs no network. This preview is not signed with Apple, so macOS blocks the installer
the first time. If you trust the place where you got it, choose Open Anyway in System Settings, under Privacy &
Security. To remove Zex again, run `sudo rm -rf /usr/local/zex /usr/local/bin/zex`.

The installer keeps one version. `zex upgrade` says where to get the installer of a newer version. To have several
versions side by side, use the install script above.

After either of these, open a new terminal and go on with `zex doctor` at the end of this section. The rest of the
section is the same by hand.

A package is a `.tar.gz` file with a `.sha256` file next to it. Open a terminal in the folder that contains both
and verify the download. On macOS:

```bash os=macos
shasum -a 256 -c zex-*.tar.gz.sha256
```

On Linux:

```bash os=linux
sha256sum -c zex-*.tar.gz.sha256
```

Unpack it and add the new folder to your `PATH`:

```bash
tar -xzf zex-*.tar.gz
export PATH="$(cd zex-*/ && pwd):$PATH"
```

There should be only one `zex-*` folder there, so delete or move any older version first.

If you downloaded the package with a browser on macOS, the system marks the files and will block `zex`, because this
preview is not signed with Apple. If you trust the place where you got the package, and the check above said `OK`,
remove the mark:

```bash os=macos
xattr -dr com.apple.quarantine zex-*/
```

The `export` only affects the current terminal. To make it permanent, add an `export` line with the full path to
`~/.zshrc` or `~/.bashrc`. Don't copy the line above, which only works from this folder; this command prints the line
to add:

```bash
echo "export PATH=\"$(dirname "$(command -v zex)"):\$PATH\""
```

Check that the machine is set up to build programs:

```bash
zex doctor
```

The first three lines must say `ok`. Lines saying `missing` further down are other systems this machine can't build
for yet, which doesn't matter for running programs here. `git` is only needed to fetch other people's packages.

## 2. The first program

Create `hello.zex`:

```zex hello.zex
fc main() {
    fix name = "Zex"
    print("Hello, {name}!")
}
```

Run it:

```bash
zex run hello.zex
```

```text
Hello, Zex!
```

`fc` declares a function. `fix` names a value that doesn't change. `{name}` in a string is replaced by the value of
`name`. `zex run` builds the program into `target/`, then runs it.

On Ubuntu, new folders are usually writable by your group. In that case `zex` keeps its cache elsewhere and prints a
note about it; the `chmod g-w` command in the note makes it go away.

## 3. Variables, lists, maps

Create `grades.zex`:

```zex grades.zex
fc average(scores: [int]): f64 {
    var sum = 0
    loop s in scores {
        sum += s
    }
    sum.to_f64() / scores.len().to_f64()
}

fc main() {
    var scores: {str: [int]} = {}
    scores["Ann"] = [8, 9, 10]
    scores["Bob"] = [6, 7]

    loop (name, list) in scores {
        fix avg = average(list)
        fix grade = if avg >= 8.0 { "very good" } else { "good" }
        print("{name}: {avg:.1}, {grade}")
    }
}
```

```bash
zex run grades.zex
```

```text
Ann: 9.0, very good
Bob: 6.5, good
```

- `var` is a variable that can change; `fix` cannot.
- `[int]` is a list of integers. `{str: [int]}` is a map from strings to lists of integers.
- The return type comes after the `:`. The last expression of a function is its result.
- `f64` is a floating-point number. `{avg:.1}` prints one digit after the decimal point.
- `{` in a string starts a value to print. Write `\{` for the brace itself: `print("\{ok}")` prints `{ok}`.
- `xs.push(7)` appends to a list `xs` declared with `var`. `loop i in 1..=3` counts from 1 to 3.
- Comments start with `//`.

## 4. Errors are values

Zex has no `null` and no exceptions. A function that can fail has a `!` after its return type, and the caller has to
handle that. Create `age.zex`:

```zex age.zex
type Age = int where 0..=150

fc parse_age(text: str): Age! {
    fix n = try text.to_int()
    try Age.check(n)
}

fc describe(age: Age): str {
    match age {
        0..=17 -> "a minor"
        _ -> "an adult"
    }
}

fc main() {
    loop text in ["42", "9", "200", "abc"] {
        fix age = parse_age(text) else {
            print("{text}: not an age")
            continue
        }
        print("{text}: {describe(age)}")
    }
}
```

```bash
zex run age.zex
```

```text
42: an adult
9: a minor
200: not an age
abc: not an age
```

- `Age` is an integer that is always between 0 and 150.
- `try` passes the error up to the caller. `else { … }` handles it on the spot.
- `match` picks a branch by value, and must cover every case.

## 5. When something is wrong

The compiler points at the problem and often suggests a fix. Create `wrong.zex`:

```zex wrong.zex
fc main() {
    fix n: int = "5"
    print(n)
}
```

```bash exit=2
zex check wrong.zex
```

```text
error[E0401]: mismatched types
 --> wrong.zex:2:18
  |
2 |     fix n: int = "5"
  |                  ^^^ expected int, found str
  = help: convert with `"5".to_int()`
error: could not compile: 1 error
```

`"5".to_int()` can fail, so once you've followed the hint you still have to handle the error as in section 4, for
example `fix n = "5".to_int() else { 0 }`.

`zex check` only checks; it doesn't run anything. Every error has a code, which you can look up:

```bash
zex explain E0401
```

## 6. A package with tests

A program with several files lives in a package:

```bash
zex new word_count
cd word_count
```

```text
created package `word_count`
```

From here to the end of section 7, run every command in the `word_count` folder, where `zex.toml` is. Add
`src/words.zex`:

```zex src/words.zex
pub fc count(text: str): {str: int} {
    var counts: {str: int} = {}
    loop w in text.split(" ") {
        if w.is_empty() { continue }
        fix word = w.to_lower()
        counts[word] = (counts.get(word) else 0) + 1
    }
    counts
}

test "large and small letters count as the same" {
    fix counts = count("One two  one")
    assert_eq(counts.get("one"), 2)
    assert_eq(counts.len(), 2)
}
```

Replace the contents of `src/main.zex`:

```zex src/main.zex
import std.env
import app.words

fc main() {
    loop text in env.args() {
        loop (word, n) in words.count(text) {
            print("{word}: {n}")
        }
    }
}
```

`app` is the package you are writing. The result of `split` can only be looped over; to index it, as in `parts[1]`,
turn it into a list with `.to_list()` first. Run the tests:

```bash
zex test
```

```text
ok    words :: large and small letters count as the same (0ms)
1 passed, 0 failed, 0 skipped
```

Run the program, with its arguments after `--` (without it, `zex` takes them for a file name):

```bash
zex run -- "one two one"
```

```text
one: 2
two: 1
```

Build an optimized, standalone executable:

```bash
zex build --release
./target/release/word_count "three three three"
```

```text
target/release/word_count
three: 3
```

## 7. Without a C compiler

`zex check` needs no C compiler. `zex run` and `zex test` can use the interpreter instead, with `--interp`:

```bash
zex run --interp -- "one two one"
```

```text
one: 2
two: 1
```

The interpreter can't run programs with `unsafe` or `extern`, tasks or threads (`spawn`, `group`, `select`,
`thread.spawn`), or some parts of the standard library. When it meets one it stops and says why.

## 8. Where to go next

The `examples/` folder next to `zex` has sample programs. Run any `.zex` file with `zex run`. One that reads standard
input, such as `wordcount.zex`, needs `zex run wordcount.zex < file`, or it waits for you to type. A subfolder with a
`zex.toml` is a package: go into it and run `zex run`. For `pkg_demo`, follow its `README.md`.

`zex help` lists all commands, including `zex fmt`, which formats code, and `zex add`, which fetches packages from
git. `zex explain E0906` lists the standard library modules. The known limits of this version are in
`docs/RELEASE-0.x.md` in the source repository.

Not in this version: an HTTP server or client, TLS, cryptography and database drivers. When a program uses something
that isn't there yet, the compiler mostly reports an `E09xx` error.

Zex's license is in `LICENSE`. A package also has `THIRD-PARTY.md`, with the notices of what is inside its programs.

To uninstall Zex, delete the folder you unpacked, `~/.zex` (the cache), and the `export` line if you added one.
