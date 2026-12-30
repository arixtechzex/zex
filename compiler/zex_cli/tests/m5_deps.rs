//! Packages that depend on others, run through the real `zex`: which
//! names are visible, tiers, two major versions of one package in
//! the same build, C code, and what isn't rebuilt. Fetching packages
//! is tested in `m5_pkg.rs`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const ZEX: &str = env!("CARGO_BIN_EXE_zex");

/// A separate directory containing these files.
fn tree(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zex-m5-deps-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    write(&dir, files);
    dir.canonicalize().unwrap()
}

fn write(dir: &Path, files: &[(&str, &str)]) {
    for (p, text) in files {
        let p = dir.join(p);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }
}

fn toml(name: &str, version: &str, rest: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\nzex = \"0.2\"\n{rest}")
}

fn zex(dir: &Path, args: &[&str]) -> Output {
    Command::new(ZEX)
        .args(args)
        .current_dir(dir)
        .env("ZEX_HOME", dir.join("home"))
        .env_remove("ZEX_TARGET_DIR")
        .output()
        .unwrap()
}

fn text(o: &Output) -> String {
    let (a, b) = (&o.stdout, &o.stderr);
    format!(
        "{}{}",
        String::from_utf8_lossy(a),
        String::from_utf8_lossy(b)
    )
}

#[track_caller]
fn ok(dir: &Path, args: &[&str]) -> String {
    let o = zex(dir, args);
    assert!(o.status.success(), "zex {args:?}: {}", text(&o));
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[track_caller]
fn passed(dir: &Path, args: &[&str], n: usize) {
    let t = ok(dir, args);
    let want = format!("\n{n} passed, 0 failed, 0 skipped\n");
    assert!(t.ends_with(&want), "{t}");
}

/// Asserts that the command fails and prints each of these.
#[track_caller]
fn fails(dir: &Path, args: &[&str], said: &[&str]) {
    let o = zex(dir, args);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(2), "{t}");
    for s in said {
        assert!(t.contains(s), "no `{s}` in:\n{t}");
    }
}

const MODELS_LIB: &str = "pub import app.user
import app.secret

pub type Money { pub cents: int }

pub fc euros(n: int): Money { Money(cents: n * 100 + secret.extra()) }

fc inner(): int { 1 }

test \"its own matter\" { assert(false) }
";
const MODELS_USER: &str = "pub type User { pub name: str }

pub fc guest(): User { User(name: \"guest\") }
";
const MODELS_SECRET: &str = "pub fc extra(): int {
    fix unused = 5
    0
}
";

/// `shop` depends on `models` in the directory next to it.
fn shop(name: &str, main: &str) -> PathBuf {
    let dep = "[dependencies]\nmodels = { path = \"../models\" }\n";
    tree(
        name,
        &[
            ("shop/zex.toml", &toml("shop", "0.1.0", dep)),
            ("shop/src/main.zex", main),
            ("models/zex.toml", &toml("models", "1.2.3", "")),
            ("models/src/lib.zex", MODELS_LIB),
            ("models/src/user.zex", MODELS_USER),
            ("models/src/secret.zex", MODELS_SECRET),
        ],
    )
    .join("shop")
}

#[test]
fn a_path_package_is_used() {
    let d = shop(
        "used",
        "import models
import models.user
import models.{Money}

fc cents(m: Money): int { m.cents }

fc main() {
    print(cents(models.euros(3)))
    print(user.guest().name)
}

test \"of the shop\" { assert_eq(cents(models.euros(1)), 100) }
",
    );
    assert_eq!(ok(&d, &["run"]), "300\nguest\n");
    assert_eq!(ok(&d, &["run", "--interp"]), "300\nguest\n");
    // The tests in `models` don't run, and warnings about it aren't shown.
    passed(&d, &["test"], 1);
    let o = zex(&d, &["check", "--strict"]);
    assert_eq!(text(&o), "");
}

#[test]
fn only_what_is_published_is_seen() {
    let d = shop("hidden", "import models.secret\nfc main() {}\n");
    fails(
        &d,
        &["check"],
        &["[E0306]", "src/main.zex:1:8", "pub import app.secret"],
    );
    write(
        &d,
        &[(
            "src/main.zex",
            "import models\nfc main() { print(models.inner()) }\n",
        )],
    );
    fails(&d, &["check"], &["[E0306]"]);
    write(
        &d,
        &[("src/main.zex", "import models.nothing\nfc main() {}\n")],
    );
    fails(&d, &["check"], &["src/main.zex:1:8"]);
}

#[test]
fn only_what_is_asked_for_is_seen() {
    let d = shop("asked", "import other\nfc main() {}\n");
    fails(&d, &["check"], &["[E1119]", "src/main.zex:1:8", "zex add"]);
    // `shop` can't see the dependencies of `models`, and `app` means each package's own modules.
    let dep = "[dependencies]\nbase = { path = \"../base\" }\n";
    write(
        &d,
        &[
            ("../models/zex.toml", &toml("models", "1.2.3", dep)),
            (
                "../models/src/lib.zex",
                "import base\nimport app.user\npub fc f(): int { base.one() + user.two() }\n",
            ),
            ("../models/src/user.zex", "pub fc two(): int { 2 }\n"),
            ("../base/zex.toml", &toml("base", "0.3.0", "")),
            ("../base/src/lib.zex", "pub fc one(): int { 1 }\n"),
            ("src/user.zex", "pub fc two(): int { 20 }\n"),
            (
                "src/main.zex",
                "import models\nimport app.user\nfc main() { print(models.f() + user.two()) }\n",
            ),
        ],
    );
    assert_eq!(ok(&d, &["run"]), "23\n");
    write(&d, &[("src/main.zex", "import base\nfc main() {}\n")]);
    fails(&d, &["check"], &["[E1119]"]);
}

#[test]
fn modules_of_the_same_name_stay_apart() {
    // The type `Money`, the module `models` and the function `euros` exist in both packages.
    let d = shop(
        "same",
        "import models
import app.models as mine

fc main() {
    print(\"{models.euros(1).cents} {mine.euros(1).cents}\")
}
",
    );
    write(
        &d,
        &[(
            "src/models.zex",
            "pub type Money { pub cents: int }\npub fc euros(n: int): Money { Money(cents: n) }\n",
        )],
    );
    assert_eq!(ok(&d, &["run"]), "100 1\n");
    let wrong = "import models
import app.models as mine
fc f(m: mine.Money) {}
fc main() { f(models.euros(1)) }
";
    write(&d, &[("src/main.zex", wrong)]);
    let said = "expected app.models.Money, found models@1.Money";
    fails(&d, &["check"], &["[E0401]", "src/main.zex:4:15", said]);
    // Other messages use the same names for the modules.
    let gone = "import models
import app.models as mine
import std.collections as many
fc main() { print(models.gone(), mine.gone(), many.gone()) }
";
    write(&d, &[("src/main.zex", gone)]);
    let of = ["models@1", "app.models", "std.collections"];
    let of = of.map(|m| format!("module `{m}` has no item `gone`"));
    fails(&d, &["check"], &of.each_ref().map(|m| m.as_str()));
}

#[test]
fn two_large_numbers_are_two_packages() {
    let dep = |a: &str, b: &str| format!("[dependencies]\n{a} = {{ path = \"../{b}\" }}\n");
    let d = tree(
        "two",
        &[
            (
                "shop/zex.toml",
                &toml(
                    "shop",
                    "0.1.0",
                    &(dep("unit", "unit1") + "via = { path = \"../via\" }\n"),
                ),
            ),
            (
                "shop/src/main.zex",
                "import unit
import via

fc main() {
    fix a = unit.make()
    fix b = via.make()
    print(\"{a.old} {via.read(b)}\")
    print(\"{unit.count()} {unit.count()} {via.count()}\")
}
",
            ),
            ("via/zex.toml", &toml("via", "0.1.0", &dep("unit", "unit2"))),
            (
                "via/src/lib.zex",
                "import unit
pub fc make(): unit.Thing { unit.make() }
pub fc read(t: unit.Thing): str { t.new }
pub fc count(): int { unit.count() }
",
            ),
            ("unit1/zex.toml", &toml("unit", "1.0.0", "")),
            (
                "unit1/src/lib.zex",
                "pub type Thing { pub old: int }
pub fc make(): Thing { Thing(old: 1) }
pub fc count(): int { 10 }
",
            ),
            ("unit2/zex.toml", &toml("unit", "2.0.0", "")),
            (
                "unit2/src/lib.zex",
                "pub type Thing { pub new: str }
pub fc make(): Thing { Thing(new: \"two\") }
pub fc count(): int { 20 }
",
            ),
        ],
    )
    .join("shop");
    let want = "1 two\n10 10 20\n";
    assert_eq!(ok(&d, &["run"]), want);
    assert_eq!(ok(&d, &["run", "--interp"]), want);
    let exe = ok(&d, &["build", "--release"]);
    let o = Command::new(d.join(exe.trim())).output().unwrap();
    assert_eq!(text(&o), want);
    let wrong = "import unit
import via
fc main() { print(via.read(unit.make())) }
";
    write(&d, &[("src/main.zex", wrong)]);
    let said = "expected unit@2.Thing, found unit@1.Thing";
    fails(&d, &["check"], &["[E0401]", "src/main.zex:3:28", said]);
}

#[test]
fn a_package_is_of_no_higher_tier() {
    let d = shop("tier", "import models\nfc main() {}\n");
    let dep = "[dependencies]\nmodels = { path = \"../models\" }\n";
    let t = toml("shop", "0.1.0", &format!("tier = \"alloc\"\n{dep}"));
    write(&d, &[("zex.toml", &t)]);
    fails(&d, &["check"], &["[E1112]", "zex.toml:7:10"]);
    write(
        &d,
        &[(
            "../models/zex.toml",
            &toml("models", "1.2.3", "tier = \"alloc\"\n"),
        )],
    );
    ok(&d, &["check"]);
    // What `models` may use depends on its own tier.
    write(
        &d,
        &[(
            "../models/src/secret.zex",
            "import std.fs\npub fc extra(): int { 0 }\n",
        )],
    );
    fails(&d, &["check"], &["[E0750]", "secret.zex:1:8"]);
}

#[test]
fn each_package_has_its_own_rules() {
    let d = shop("rules", "import models\nfc main() { print(models.f()) }\n");
    let dep = "unsafe = \"deny\"\n[dependencies]\nmodels = { path = \"../models\", features = [\"big\"] }\n";
    write(
        &d,
        &[
            ("zex.toml", &toml("shop", "0.1.0", dep)),
            (
                "../models/zex.toml",
                &toml("models", "1.0.0", "[features]\nbig = []\nsmall = []\n"),
            ),
            (
                "../models/src/lib.zex",
                "import core.ptr
pub fc f(): int {
    var x = 5
    // AN TOÀN VÌ: con trỏ tới biến còn sống
    fix p = ptr.of(mut x)
    unsafe { p.write(6) }
    x + g() + h()
}
@if(build.feature(\"big\"))
fc g(): int { 100 }
@if(!build.feature(\"big\"))
fc g(): int { 200 }
@if(build.feature(\"small\"))
fc h(): int { 1000 }
@if(!build.feature(\"small\"))
fc h(): int { 2000 }
",
            ),
        ],
    );
    assert_eq!(ok(&d, &["run"]), "2106\n");
    // `zex check --strict` lists the packages that contain `unsafe`.
    let o = zex(&d, &["check", "--strict"]);
    assert_eq!(text(&o), "models 1.0.0 has `unsafe`\n");
}

#[test]
fn packages_for_tests() {
    let d = shop("dev", "fc main() {}\n");
    let dep = "[dev-dependencies]\nmodels = { path = \"../models\" }\n";
    write(
        &d,
        &[
            ("zex.toml", &toml("shop", "0.1.0", dep)),
            (
                "tests/all.zex",
                "import models\ntest \"b\" { assert_eq(models.euros(2).cents, 200) }\n",
            ),
        ],
    );
    passed(&d, &["test"], 1);
    passed(&d, &["test", "tests/all.zex"], 1);
    ok(&d, &["run"]);
    write(&d, &[("src/main.zex", "import models\nfc main() {}\n")]);
    fails(&d, &["check"], &["[E1119]", "dev-dependencies"]);
    fails(&d, &["test"], &["[E1119]", "dev-dependencies"]);
}

const C_LIB: &str = "extern \"C\" { fc NAME_c(x: i32): i32 }
pub fc run(x: int): int {
    // AN TOÀN VÌ: hàm C chỉ tính trên số
    unsafe { NAME_c(x.to_i32()).to_int() }
}
";

/// A package with a C file that includes a header of its own.
fn with_c(name: &str, header: &str, n: i32) -> Vec<(String, String)> {
    let link = "[link]\nc_sources = [\"c/code.c\"]\nc_include = [\"c/include\"]\n";
    vec![
        (format!("{name}/zex.toml"), toml(name, "1.0.0", link)),
        (format!("{name}/src/lib.zex"), C_LIB.replace("NAME", name)),
        (
            format!("{name}/c/code.c"),
            format!("#include <{header}>\nint {name}_c(int x) {{ return x * {name}_N; }}\n"),
        ),
        (
            format!("{name}/c/include/{header}"),
            format!("#define {name}_N {n}\n"),
        ),
    ]
}

#[test]
fn c_code_of_packages_is_built_in() {
    let both = |second: &str| {
        let mut v = with_c("aa", "aa.h", 2);
        v.extend(with_c("bb", second, 3));
        let dep = "[dependencies]\naa = { path = \"../aa\" }\nbb = { path = \"../bb\" }\n";
        v.push(("shop/zex.toml".into(), toml("shop", "0.1.0", dep)));
        let main = "import aa\nimport bb\nfc main() { print(\"{aa.run(5)} {bb.run(5)}\") }\n";
        v.push(("shop/src/main.zex".into(), main.into()));
        v
    };
    let as_ref = |v: &[(String, String)]| -> PathBuf {
        let v: Vec<(&str, &str)> = v.iter().map(|x| (&*x.0, &*x.1)).collect();
        tree("c", &v).join("shop")
    };
    let d = as_ref(&both("bb.h"));
    assert_eq!(ok(&d, &["run"]), "10 15\n");
    // A change to its C code is noticed.
    write(&d, &[("../bb/c/include/bb.h", "#define bb_N 4\n")]);
    assert_eq!(ok(&d, &["run"]), "10 20\n");
    // Each C file sees its own package's headers, whatever the other packages contain.
    for h in ["aa.h", "Aa.h", "stdlib.h", "SYS/x.h"] {
        assert_eq!(ok(&as_ref(&both(h)), &["run"]), "10 15\n", "{h}");
    }
    let d = as_ref(&both("bb.h"));
    let code = "#include <aa.h>\nint bb_c(int x) { return x * aa_N; }\n";
    write(&d, &[("../bb/c/code.c", code)]);
    fails(&d, &["build"], &["aa.h", "code.c"]);
}

/// Building someone else's project writes nothing outside it.
#[cfg(unix)]
#[test]
fn links_in_target() {
    use std::os::unix::fs::symlink;
    let d = shop("links", "fc main() { print(1) }\n");
    let (out, t) = (d.join("../out"), d.join("target"));
    write(&out, &[("mine", "x")]);
    let files = || fs::read_dir(&out).unwrap().count();
    for at in [
        "target",
        "target/debug",
        "target/debug/gen.c",
        "target/debug/gen.o",
    ] {
        let _ = fs::remove_dir_all(&t);
        fs::create_dir_all(d.join(at).parent().unwrap()).unwrap();
        symlink(&out, d.join(at)).unwrap();
        // This user has no stamp there yet, so it is E1123.
        fails(&d, &["build"], &["E1123", &format!("`{at}` is a link to")]);
        assert_eq!(files(), 1, "{at}");
        fs::remove_file(d.join(at)).unwrap();
    }
    ok(&d, &["build"]);
    // A file that is going to be written.
    let gen = fs::read_dir(t.join("debug/gen.c")).unwrap().flatten();
    let mut gen = gen.map(|f| f.path()).filter(|p| p.is_dir());
    let gen = gen.next().unwrap();
    let c = fs::read_dir(&gen).unwrap().flatten().map(|f| f.path());
    let c = c
        .into_iter()
        .find(|f| f.extension().is_some_and(|x| x == "c"));
    let c = c.unwrap();
    fs::remove_file(&c).unwrap();
    symlink(out.join("mine"), &c).unwrap();
    write(&d, &[("src/main.zex", "fc main() { print(2) }\n")]);
    fails(&d, &["build"], &["is a link that zex did not make"]);
    assert_eq!(fs::read_to_string(out.join("mine")).unwrap(), "x");
    // A legitimate use: `target` on another disk. The first time the user has to name it
    // explicitly; after that their stamp is there.
    fs::remove_dir_all(&t).unwrap();
    fs::remove_file(out.join("mine")).unwrap();
    symlink(&out, &t).unwrap();
    fails(&d, &["run"], &["E1123"]);
    let o = Command::new(ZEX)
        .args(["run"])
        .current_dir(&d)
        .env("ZEX_HOME", d.join("home"))
        .env("ZEX_TARGET_DIR", &out)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(ok(&d, &["run"]), "2\n");
    assert_eq!(ok(&d, &["run"]), "2\n");
}

/// Text from a file can't move the cursor when it is quoted in a message, and a URL in the wrong
/// place doesn't reveal its password.
#[test]
fn what_messages_show() {
    let d = shop(
        "shown",
        "fc main() { // \u{1b}[2K\u{202e}\n    nothing() }\n",
    );
    write(
        &d,
        &[(
            "src/main.zex",
            "fc main() { nothing(\"\u{1b}[2K\u{202e}\u{7}\") }\n",
        )],
    );
    let t = text(&zex(&d, &["check"]));
    assert!(
        t.contains("error[E") && !t.contains(['\u{1b}', '\u{202e}', '\u{7}']),
        "{t:?}"
    );
    for dep in [
        "a = { git = me:s3cret@example.com:a, tag = \"v1.0.0\" }",
        "\"https://me:s3cret@example.com/x\" = { path = \"../models\" }",
        "\"https://me:s3cret@example.com/x\" = 3",
        "a = { \"https://me:s3cret@example.com/x\" = 3 }",
        "a = { git = \"me:s3cret@example.com:a\" } # as https://example.com/~me@x",
        "a = me:s3cret",
    ] {
        let dep = format!("[dependencies]\n{dep}\n");
        write(&d, &[("zex.toml", &toml("shop", "0.1.0", &dep))]);
        let o = zex(&d, &["check"]);
        let t = text(&o);
        assert!(
            t.contains("error[E") && !t.contains("s3cret@"),
            "{dep}: {t}"
        );
    }
    // File names, in output for people and for programs.
    write(
        &d,
        &[
            ("zex.toml", &toml("shop", "0.1.0", "")),
            ("src/main.zex", "fc main() { }\n"),
            (
                "src/bin/\u{1b}[31m\u{202e}a.zex",
                "fc main()  { nothing() }\n",
            ),
            ("src/bin/b\nerror: c.zex", "fc main() { nothing() }\n"),
        ],
    );
    let strange = ['\u{1b}', '\u{202e}'];
    for args in [&["fmt", "--check"][..], &["check"], &["build"], &["run"]] {
        let t = text(&zex(&d, args));
        assert!(!t.contains(strange), "{args:?}: {t:?}");
        assert!(!t.contains("\nerror: c.zex"), "{args:?}: {t:?}");
    }
    let t = text(&zex(&d, &["check", "--format", "json"]));
    assert!(t.contains("\\u001b[31m\\u202ea.zex"), "{t}");
    assert!(!t.contains(strange), "{t:?}");
    fs::remove_dir_all(d.join("src/bin")).unwrap();
    // Even with a huge number of errors on one line, the command finishes.
    let many = format!("fc main() {{ {} }}\n", "a(b, c); ".repeat(50_000));
    write(
        &d,
        &[
            ("zex.toml", &toml("shop", "0.1.0", "")),
            ("src/main.zex", &many),
        ],
    );
    let t = text(&zex(&d, &["check"]));
    assert!(
        t.contains("more are not shown") && t.len() < 3_000_000,
        "{}",
        t.len()
    );
}

#[test]
fn what_is_built_is_built_again_only_after_a_change() {
    let d = shop(
        "again",
        "import models\nfc main() { print(models.euros(3).cents) }\n",
    );
    ok(&d, &["build"]);
    let exe = d.join("target/debug/shop");
    let when = |p: &Path| fs::metadata(p).unwrap().modified().unwrap();
    assert!(
        exe.is_file(),
        "{:?}",
        fs::read_dir(d.join("target")).unwrap().collect::<Vec<_>>()
    );
    let first = when(&exe);
    ok(&d, &["build"]);
    assert_eq!(when(&exe), first);
    write(
        &d,
        &[("../models/src/secret.zex", "pub fc extra(): int { 7 }\n")],
    );
    assert_eq!(ok(&d, &["run"]), "307\n");
    // A change to its `zex.toml` counts too, even if no source changes.
    write(
        &d,
        &[(
            "../models/zex.toml",
            &toml("models", "1.2.3", "tier = \"nothing\"\n"),
        )],
    );
    fails(&d, &["run"], &["[E1003]"]);
}

#[test]
fn a_panic_names_the_file_of_the_package() {
    let d = shop("panic", "import models\nfc main() { models.stop() }\n");
    write(
        &d,
        &[(
            "../models/src/lib.zex",
            "pub fc stop() {\n    panic(\"here\")\n}\n",
        )],
    );
    for how in [&["run"][..], &["run", "--interp"]] {
        let o = zex(&d, how);
        assert_eq!(o.status.code(), Some(101));
        assert!(
            text(&o).contains("../models/src/lib.zex:2:5"),
            "{}",
            text(&o)
        );
    }
}
