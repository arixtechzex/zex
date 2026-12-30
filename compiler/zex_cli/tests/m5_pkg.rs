//! Packages from the user's point of view: the `zex` commands, with
//! repositories created here. These tests need `git` and fail without it. None
//! of them uses the network, because a git configuration redirects
//! `https://example.com/` to a local directory.

#[path = "../../zex_pkg/tests/common/mod.rs"]
mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

struct World {
    d: PathBuf,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.d);
    }
}

fn write(file: &Path, text: &str) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

/// The output of a command that must succeed or fail as `ok` says.
#[track_caller]
fn text(out: Output, ok: bool) -> String {
    let all = [out.stdout, out.stderr].concat();
    let all = String::from_utf8(all).unwrap();
    assert_eq!(out.status.success(), ok, "{all}");
    // 2 means that something is wrong with the input; a panic has a different code.
    assert!(
        ok || out.status.code() == Some(2),
        "{:?}\n{all}",
        out.status
    );
    all
}

impl World {
    /// An app `shop`, and no packages yet.
    fn new() -> World {
        static N: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "m5-pkg-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        );
        let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let w = World {
            d: d.canonicalize().unwrap(),
        };
        let config = format!(
            "[url \"file://{}/\"]\n\tinsteadOf = https://example.com/\n",
            w.d.join("repos").display()
        );
        write(&w.d.join("gitconfig"), &config);
        w.app("shop", "", "fc main() { print(\"none\") }\n");
        w
    }

    fn app(&self, name: &str, more: &str, main: &str) {
        self.toml(name, more);
        write(&self.d.join(name).join("src/main.zex"), main);
    }

    fn toml(&self, name: &str, more: &str) {
        let text = format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n{more}");
        write(&self.d.join(name).join("zex.toml"), &text);
    }

    fn git(&self, dir: &Path, args: &[&str]) {
        let s = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "init.defaultBranch=main"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .expect("these tests need `git`");
        assert!(s.success(), "git {args:?}");
    }

    /// Tags a release of `https://example.com/zex/<name>`.
    fn release(&self, name: &str, version: &str, more: &str, lib: &str) {
        let r = self.d.join("repos/zex").join(name);
        let toml = format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\n{more}");
        write(&r.join("zex.toml"), &toml);
        write(&r.join("src/lib.zex"), lib);
        if !r.join(".git").exists() {
            self.git(&r, &["init", "-q"]);
        }
        self.git(&r, &["add", "-A"]);
        self.git(&r, &["commit", "-q", "--allow-empty", "-m", "x"]);
        self.git(&r, &["tag", &format!("v{version}")]);
    }

    fn command(&self, dir: &str, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_zex"));
        c.args(args)
            .current_dir(self.d.join(dir))
            .env("ZEX_HOME", self.d.join("home"))
            .env("GIT_CONFIG_GLOBAL", self.d.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1");
        c
    }

    #[track_caller]
    fn zex(&self, line: &str) -> String {
        let args: Vec<&str> = line.split(' ').collect();
        text(self.command("shop", &args).output().unwrap(), true)
    }

    /// Asserts that the command gives this error and no other.
    #[track_caller]
    fn fails(&self, line: &str, code: &str) -> String {
        let args: Vec<&str> = line.split(' ').collect();
        let said = text(self.command("shop", &args).output().unwrap(), false);
        assert!(said.contains(&format!("error[{code}]")), "{code}:\n{said}");
        assert_eq!(said.matches("error[").count(), 1, "{said}");
        said
    }

    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.d.join(file)).unwrap()
    }
}

const ONE: &str = "pub fc n(): int { 1 }\n";

#[test]
fn a_project_with_packages() {
    let w = World::new();
    w.release(
        "html",
        "1.0.0",
        "",
        "pub fc tag(s: str): str { \"<b>{s}</b>\" }\n",
    );
    let needs =
        "[dependencies]\nhtml = { git = \"https://example.com/zex/html\", tag = \"v1.0.0\" }\n";
    let lib = "import html\n\npub fc bold(s: str): str { html.tag(s) }\n";
    w.release("markdown", "1.4.0", needs, lib);
    let said = w.zex("add https://example.com/zex/markdown");
    assert!(
        said.contains("+ html") && said.contains("only safe Zex"),
        "{said}"
    );
    let main = "import markdown\n\nfc main() { print(markdown.bold(\"hi\")) }\n";
    write(&w.d.join("shop/src/main.zex"), main);
    assert_eq!(w.zex("run"), "<b>hi</b>\n");
    assert_eq!(w.zex("run --locked --offline"), "<b>hi</b>\n");
    // Build from `vendor/`, without the cache and the repositories.
    w.zex("vendor");
    w.zex("vendor --verify");
    for n in ["home", "repos"] {
        fs::rename(w.d.join(n), w.d.join(format!("{n}-away"))).unwrap();
    }
    assert_eq!(w.zex("run --locked --offline"), "<b>hi</b>\n");
    let file = w.d.join("shop/vendor/html-1.0.0/src/lib.zex");
    let was = fs::read_to_string(&file).unwrap();
    fs::write(&file, was.replace("<b>", "<i>")).unwrap();
    w.fails("run", "E1105");
    for n in ["home", "repos"] {
        let _ = fs::remove_dir_all(w.d.join(n));
        fs::rename(w.d.join(format!("{n}-away")), w.d.join(n)).unwrap();
    }
    w.zex("vendor");
    assert_eq!(w.zex("run"), "<b>hi</b>\n");
    w.zex("remove markdown");
    assert!(!w.read("shop/zex.lock").contains("html"));
    assert!(!w.d.join("shop/vendor/html-1.0.0").exists());
    w.fails("check", "E1119");
}

/// For codes whose example in `zex explain` is a command: runs that command, then does
/// what the explanation suggests.
#[test]
fn the_examples_of_zex_explain() {
    let url = |n: &str| format!("https://example.com/zex/{n}");
    let dep = |n: &str, v: &str| format!("{n} = {{ git = \"{}\", tag = \"v{v}\" }}\n", url(n));
    let shop = |w: &World, deps: &str| w.toml("shop", &format!("[dependencies]\n{deps}"));
    let md = "https://example.com/zex/markdown";

    // E1130
    let w = World::new();
    w.toml("markdown", "");
    write(&w.d.join("markdown/src/lib.zex"), ONE);
    shop(&w, "md = { path = \"../markdown\" }\n");
    w.fails("build", "E1130");
    shop(&w, "markdown = { path = \"../markdown\" }\n");
    w.zex("build");
    // E1112 with the same two packages: a lower-tier package depends on one of tier `std`.
    let low = "tier = \"core\"\n[dependencies]\nmarkdown = { path = \"../markdown\" }\n";
    w.toml("shop", low);
    w.fails("check", "E1112");
    w.toml("shop", &low.replace("core", "std"));
    w.zex("check");
    // E1115
    w.toml(
        "markdown",
        "[dependencies]\nshop = { path = \"../shop\" }\n",
    );
    w.fails("build", "E1115");

    // E1104, E1110, E1111, E1117, E1118, E1120
    let w = World::new();
    w.release("markdown", "1.4.0", "[features]\nwebp = []\n", ONE);
    w.fails(&format!("add {md} --tag stable"), "E1104");
    w.fails("add https://example.com/zex/markdwon --tag v1.4.0", "E1110");
    w.fails(&format!("add {md} --tag v9.9.9"), "E1117");
    let add = format!("add {md} --tag v1.4.0 --features web");
    w.fails(&format!("{add}pp"), "E1118");
    w.zex(&format!("{add}p"));
    w.fails("remove markdwon", "E1120");
    w.fails(&add, "E1120");
    let home = w.d.join("home");
    fs::rename(&home, w.d.join("away")).unwrap();
    w.fails("build --offline", "E1111");
    w.zex("build");

    // E1106, E1107, E1114
    let toml = w.read("shop/zex.toml");
    w.release("html", "1.0.0", "", ONE);
    write(
        &w.d.join("shop/zex.toml"),
        &format!("{toml}{}", dep("html", "1.0.0")),
    );
    w.fails("build", "E1106");
    w.zex("update");
    w.zex("build");
    write(&w.d.join("shop/zex.toml"), &toml);
    w.zex("build");
    w.fails("build --locked", "E1107");
    w.zex("update");
    w.zex("build --locked");
    write(&w.d.join("shop/zex.lock"), "lock = 99\n");
    w.fails("build", "E1114");
    fs::remove_file(w.d.join("shop/zex.lock")).unwrap();
    w.zex("update");
    w.zex("build");

    // E1113
    let c = "extern \"C\" fc abs(x: c_int): c_int\n";
    w.release(
        "markdown",
        "1.5.0",
        "[features]\nwebp = []\n",
        &format!("{ONE}{c}"),
    );
    let before = w.read("shop/zex.lock");
    w.fails("update markdown", "E1113");
    assert_eq!(w.read("shop/zex.lock"), before);
    let toml = w.read("shop/zex.toml");
    w.zex("update markdown --allow markdown");
    // The same when `add` or `remove` would bring it in.
    write(&w.d.join("shop/zex.lock"), &before);
    let by_hand = toml.replace("v1.4.0", "v1.5.0") + &dep("html", "1.0.0");
    write(&w.d.join("shop/zex.toml"), &by_hand);
    w.fails("remove html", "E1113");
    w.zex("remove html --allow markdown");
    w.zex("remove markdown");

    // E1103: another package depends on a fork by somebody else.
    shop(&w, "");
    let fork = dep("markdown", "1.4.1").replace("/zex/", "/zex/fork-");
    w.release("html", "1.1.0", &format!("[dependencies]\n{fork}"), ONE);
    let r = w.d.join("repos/zex");
    w.release("markdown", "1.4.1", "", ONE);
    fs::create_dir(r.join("fork-markdown")).unwrap();
    w.git(&r, &["clone", "-q", "--bare", "markdown", "fork-markdown"]);
    w.zex("add https://example.com/zex/fork-markdown --tag v1.4.1");
    w.zex("remove markdown");
    w.zex(&format!("add {md} --tag v1.4.0"));
    w.fails(&format!("add {}", url("html")), "E1103");
    w.zex("remove markdown");
    w.zex(&format!("add {}", url("html")));

    // E1105, here for a tag. For files in `vendor/` see `a_project_with_packages`.
    let w = World::new();
    w.release("markdown", "1.4.0", "", ONE);
    w.zex(&format!("add {md}"));
    let r = w.d.join("repos/zex/markdown");
    w.git(&r, &["tag", "-d", "v1.4.0"]);
    w.release("markdown", "1.4.0", "", "pub fc n(): int { 666 }\n");
    w.zex("build");
    w.fails("update markdown", "E1105");
    let hash = format!("sha256:{}", "0".repeat(64));
    w.zex("remove markdown");
    w.fails(&format!("add {md} --hash {hash}"), "E1105");

    // E1108, E1109
    w.release(
        "models",
        "1.0.0",
        "",
        &format!("{ONE}{}", "// more\n".repeat(400)),
    );
    let add = format!("add {} --tag v1.0.0", url("models"));
    w.fails(&format!("{add} --max-size 2kb"), "E1109");
    w.zex(&format!("{add} --max-size 500mb"));
    // It is cached now, and every command applies its own size limit.
    for c in ["check", "build", "run", "test"] {
        let said = w.fails(&format!("{c} --max-size 2kb"), "E1109");
        assert!(said.contains("it is in the cache"), "{said}");
        assert!(said.contains("`--max-size 1mb` allows it"), "{said}");
        w.zex(&format!("{c} --max-size 1mb"));
        w.zex(c);
    }
    #[cfg(unix)]
    {
        w.release("links", "1.0.1", "", ONE);
        let l = w.d.join("repos/zex/links/src/more.zex");
        std::os::unix::fs::symlink("/etc/passwd", l).unwrap();
        w.release("links", "1.0.0", "", ONE);
        w.fails(&format!("add {} --tag v1.0.0", url("links")), "E1108");
        w.zex(&format!("add {} --tag v1.0.1", url("links")));
    }
}

/// Two major versions of one package count as two packages, each with
/// its own types and statics.
#[test]
fn two_large_numbers_in_one_build() {
    let w = World::new();
    w.release("n", "1.0.0", "", ONE);
    let dep = |v: &str| {
        format!("[dependencies]\nn = {{ git = \"https://example.com/zex/n\", tag = \"v{v}\" }}\n")
    };
    w.release(
        "a",
        "1.0.0",
        &dep("1.0.0"),
        "import n\n\npub fc f(): int { n.n() }\n",
    );
    w.release("n", "2.0.0", "", "pub fc n(): int { 2 }\n");
    w.zex("add https://example.com/zex/a");
    w.zex("add https://example.com/zex/n");
    let main = "import a\nimport n\n\nfc main() { print(\"{a.f()} {n.n()}\") }\n";
    write(&w.d.join("shop/src/main.zex"), main);
    assert_eq!(w.zex("run --locked"), "1 2\n");
}

/// Several processes sharing a cache that starts out empty.
#[test]
fn two_at_once() {
    let w = World::new();
    w.release("html", "1.0.0", "", ONE);
    let needs =
        "[dependencies]\nhtml = { git = \"https://example.com/zex/html\", tag = \"v1.0.0\" }\n";
    w.release("markdown", "1.4.0", needs, ONE);
    let projects: Vec<String> = (0..4).map(|i| format!("p{i}")).collect();
    for p in &projects {
        w.app(p, "", "fc main() { }\n");
    }
    let all = |args: &[&str]| {
        let start = |p: &String| {
            let mut c = w.command(p, args);
            c.stdout(Stdio::piped()).stderr(Stdio::piped());
            c.spawn().unwrap()
        };
        let all: Vec<_> = projects.iter().map(start).collect();
        for c in all {
            text(c.wait_with_output().unwrap(), true);
        }
    };
    all(&["add", "https://example.com/zex/markdown"]);
    let lock = w.read("p0/zex.lock");
    assert!(lock.contains("[\"html 1\"]"));
    for p in &projects {
        assert_eq!(w.read(&format!("{p}/zex.lock")), lock);
    }
    fs::remove_dir_all(w.d.join("home")).unwrap();
    all(&["check", "--locked"]);
    // Nothing half-finished is left.
    let pkg = fs::read_dir(w.d.join("home/pkg")).unwrap();
    assert_eq!(pkg.count(), 2);
    // Both change the same project: the last one wins, and the files are intact.
    let two = ["markdown", "html"].map(|n| {
        let mut c = w.command("shop", &["add", &format!("https://example.com/zex/{n}")]);
        c.stdout(Stdio::piped()).stderr(Stdio::piped());
        c.spawn().unwrap()
    });
    for c in two {
        text(c.wait_with_output().unwrap(), true);
    }
    w.zex("update");
    w.zex("check --locked");
}

/// User names and passwords are never shown, neither by zex nor by `git`, which
/// prints the URL it was redirected to.
#[test]
fn passwords_are_not_shown() {
    let w = World::new();
    let hidden = |said: String| {
        assert!(!said.contains("hunter2") && !said.contains("bob"), "{said}");
    };
    for a in [
        "https://bob:hunter2@example.com/zex/a",
        "https://hunter2@example.com/zex/a",
        "ssh://bob:hunter2@example.com/zex/a",
        "http://bob:hunter2@example.com/zex/a",
        "bob:hunter2@example.com:zex/a",
        "ext::bob:hunter2@example.com",
    ] {
        hidden(w.fails(&format!("add {a}"), "E1129"));
        hidden(w.fails(&format!("add {a} --tag v1.0.0"), "E1129"));
        w.toml(
            "shop",
            &format!("[dependencies]\na = {{ git = \"{a}\", tag = \"v1.0.0\" }}\n"),
        );
        for c in ["check", "build", "update", "vendor"] {
            hidden(w.fails(c, "E1129"));
        }
        w.toml("shop", "");
    }
    // Nothing listens on port 1, so this fails right away.
    let config = "[url \"https://bob:hunter2@127.0.0.1:1/\"]\n\tinsteadOf = https://example.com/\n";
    write(&w.d.join("gitconfig"), config);
    let said = w.fails("add https://example.com/zex/a", "E1110");
    assert!(said.contains("127.0.0.1"), "{said}");
    hidden(said);
    hidden(w.fails("add https://example.com/zex/a --tag v1.0.0", "E1110"));
    let rev = "0123456789abcdef0123456789abcdef01234567";
    hidden(w.fails(
        &format!("add https://example.com/zex/a --rev {rev}"),
        "E1110",
    ));
}

/// A URL can also end up where a name or another value belongs.
#[test]
fn passwords_in_wrong_places() {
    let w = World::new();
    let hidden = |said: String| {
        assert!(!said.contains("s3cret"), "{said}");
    };
    let u = "https://u:s3cret@example.com/x";
    let any = |line: &str| {
        let args: Vec<&str> = line.split(' ').collect();
        hidden(text(w.command("shop", &args).output().unwrap(), false));
    };
    for line in [
        "add --path U",
        "remove U",
        "update U",
        "add a --tag U",
        "add a --rev U",
        "add a --hash U",
        "add a --max-size U",
        "add --token=U",
        "vendor --token=U",
        "add https://example.com/x --allow U --tag U",
    ] {
        any(&line.replace('U', u));
    }
    for lines in [
        "x = { git = \"U\" }",
        "\"U\" = \"v1.0.0\"",
        "\"U\" = { tag = \"v1.0.0\" }",
        "x = { git = \"https://example.com/x\", \"U\" = \"v1.0.0\" }",
        "x = { path = \"U\" }",
        "x = { path = \".\", features = [\"U\"] }",
        "x = 1\nx = \"U\"",
    ] {
        w.toml(
            "shop",
            &format!("[dependencies]\n{}\n", lines.replace('U', u)),
        );
        for c in ["update", "vendor", "remove y", "add https://example.com/x"] {
            any(c);
        }
    }
    // The existing names, as listed in the help for `remove`.
    w.toml("shop", "");
    for lines in [
        "[\"U 1\"]\nversion = \"1.0.0\"\n",
        "[\"a 1\"]\n\"U\" = 1\n",
        "[\"a 1\"]\nversion = \"U\"\n",
        "\"U\" = 1\n\"U\" = 2\n",
    ] {
        let lock = format!("lock = 1\n{}", lines.replace('U', u));
        write(&w.d.join("shop/zex.lock"), &lock);
        for c in ["update", "vendor", "vendor --verify", "check --locked"] {
            any(c);
        }
    }
}

/// `git` starts other processes, which write what a server sends. They must end
/// together with `zex`, however it ends.
#[cfg(unix)]
#[test]
fn nothing_goes_on_without_zex() {
    let w = World::new();
    let rev = "1".repeat(40);
    let args = ["add", "ssh://example.com/endless", "--rev", &rev];
    let mut c = w.command("shop", &args);
    c.env("GIT_SSH_COMMAND", common::server(&w.d))
        .env("GIT_SSH_VARIANT", "simple")
        .stderr(Stdio::null());
    let mut zex = c.spawn().unwrap();
    let wait = |what: &str, done: &dyn Fn() -> bool| {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !done() {
            assert!(std::time::Instant::now() < end, "{what}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    };
    let packs = || -> u64 {
        let all = fs::read_dir(w.d.join("home/git")).into_iter().flatten();
        let packs = all.map(|e| e.unwrap().path().join("objects/pack"));
        let files = packs.flat_map(|p| fs::read_dir(p).into_iter().flatten());
        files
            .map(|f| f.unwrap().metadata().map_or(0, |m| m.len()))
            .sum()
    };
    wait("nothing comes", &|| packs() > 2 << 20);
    zex.kill().unwrap();
    zex.wait().unwrap();
    let pid = w.read("endless");
    wait("the server goes on", &|| {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", "kill -0 \"$1\" 2>/dev/null", "sh", pid.trim()]);
        !c.status().unwrap().success()
    });
    std::thread::sleep(std::time::Duration::from_millis(200));
    let now = packs();
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(packs(), now);
}

#[test]
fn what_the_commands_take() {
    let w = World::new();
    let said = |line: &str| {
        let args: Vec<&str> = line.split(' ').collect();
        text(w.command("shop", &args).output().unwrap(), false)
    };
    for (line, has) in [
        ("add", "the address of one package"),
        ("add a b", "the address of one package"),
        ("add a --tag", "takes a value"),
        ("add a --tag v1.0.0 --rev x", "not both"),
        ("add a --hash 0123", "`sha256:`"),
        ("add --path ../a --tag v1.0.0", "with `--path`"),
        ("add a --max-size lots", "`500mb`"),
        ("vendor --allow a", "unknown option `--allow`"),
        ("remove", "the name of one package"),
        ("remove a --allow", "takes a value"),
        ("update a b", "at most one name"),
        ("vendor a", "takes no names"),
        ("vendor --locked", "unknown option `--locked`"),
    ] {
        let s = said(line);
        assert!(s.contains(has), "{line}: {s}");
    }
    fs::remove_file(w.d.join("shop/zex.toml")).unwrap();
    assert!(said("update").contains("no zex.toml"));
}

/// Every command that reads the package reports an unreadable `zex.lock`, even if
/// the package has no dependencies.
#[test]
fn a_wrong_lock_is_said_without_packages() {
    let w = World::new();
    let lock = w.d.join("shop/zex.lock");
    for wrong in ["lock = 99\n", "", "lock = 1\nmore = 2\n", "no lock"] {
        write(&lock, wrong);
        for c in ["check", "build", "run", "test", "check --strict"] {
            w.fails(c, "E1114");
        }
        // Checking a single file of the package involves the package too.
        w.fails("check src/main.zex", "E1114");
    }
    write(&lock, "lock = 1\n");
    w.zex("check");
    w.zex("run");
    // With path dependencies, which need no entry in the lock file.
    w.app("part", "", "");
    write(&w.d.join("part/src/lib.zex"), ONE);
    w.toml("shop", "[dependencies]\npart = { path = \"../part\" }\n");
    w.zex("check");
    write(&lock, "lock = 99\n");
    w.fails("check", "E1114");
    fs::remove_file(&lock).unwrap();
    w.zex("check");
}
