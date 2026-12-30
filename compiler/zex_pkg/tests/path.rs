//! Path dependencies: no repository, no `zex.lock`.

mod common;

use std::fs;

use common::*;
use zex_pkg::Can;

#[test]
fn a_graph_of_directories_needs_no_lock() {
    let d = dir();
    let at = |n: &str| d.0.join(n);
    package(
        &at("shop"),
        "shop",
        "0.3.1",
        "[dependencies]\na = { path = \"../libs/a\" }\nb = { path = \"../b\", features = [\"x\"] }\n[dev-dependencies]\nfake = { path = \"fake\" }\n",
    );
    package(&at("shop/fake"), "fake", "0.1.0", "");
    // `b` again, through another path and with another feature.
    package(
        &at("libs/a"),
        "a",
        "1.2.0",
        "[dependencies.b]\npath = \"../../libs/../b\"\nfeatures = [\"y\"]\n[dev-dependencies]\nnone = { path = \"none\" }\n",
    );
    package(
        &at("b"),
        "b",
        "2.0.0",
        "[dependencies]\nc = { path = \"../c\", optional = true }\n[features]\ndefault = [\"w\"]\nw = []\nx = []\ny = [\"dep:c\", \"c/deep\"]\nz = []\n",
    );
    package(&at("c"), "c", "0.1.0", "[features]\ndeep = []\n");
    let o = options(&d);
    let r = resolve(&at("shop"), false, &o).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        graph(&r),
        [
            "shop 0.3.1[] -> a 1.2.0, b 2.0.0",
            "a 1.2.0[] -> b 2.0.0",
            "b 2.0.0[default,w,x,y] -> c 0.1.0",
            "c 0.1.0[deep] -> ",
        ]
    );
    let ps = &r.graph.packages;
    assert!(ps[0].is_root && !ps[1].is_root && ps.iter().all(|p| !p.fetched));
    assert_eq!(ps[2].dir, at("b").canonicalize().unwrap());
    let want: Vec<_> = ["shop", "libs/a", "b", "c"]
        .map(|n| at(n).join("zex.toml"))
        .into();
    assert_eq!(r.files, want);
    // Including the dev dependencies.
    let r = resolve(&at("shop"), true, &o).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        graph(&r)[0],
        "shop 0.3.1[] -> a 1.2.0, b 2.0.0, fake 0.1.0 (dev)"
    );
    assert!(!at("home").exists() && !at("shop/zex.lock").exists());
}

#[test]
fn without_dependencies_only_the_lock_is_read() {
    let d = dir();
    let lock = d.0.join("zex.lock");
    package(&d.0, "a", "1.0.0", "");
    let r = resolve(&d.0, true, &options(&d)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(graph(&r), ["a 1.0.0[] -> "]);
    assert_eq!(r.files, [d.0.join("zex.toml")]);
    write(&lock, "lock = 1\n");
    let r = resolve(&d.0, true, &options(&d)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(graph(&r), ["a 1.0.0[] -> "]);
    assert_eq!(r.files, [d.0.join("zex.toml"), lock.clone()]);
    write(&lock, "no lock at all");
    fails(resolve(&d.0, true, &options(&d)), "E1114", &[]);
    assert!(!d.0.join("home").exists());
}

#[test]
fn two_large_numbers_are_two_packages() {
    let d = dir();
    let dep = |n: &str| format!("[dependencies]\nm = {{ path = \"{n}\" }}\n");
    let at = |n: &str| d.0.join(n);
    let a = format!("{}a = {{ path = \"a\" }}\n", dep("m1"));
    package(&at(""), "top", "1.0.0", &a);
    package(&at("a"), "a", "1.0.0", &dep("../m2"));
    package(&at("m1"), "m", "1.9.0", "");
    package(&at("m2"), "m", "2.0.0", "");
    let r = resolve(&at(""), false, &options(&d)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        graph(&r),
        [
            "top 1.0.0[] -> m 1.9.0, a 1.0.0",
            "m 1.9.0[] -> ",
            "a 1.0.0[] -> m 2.0.0",
            "m 2.0.0[] -> "
        ]
    );
    // The same major version twice.
    package(&at("m2"), "m", "1.0.0", "");
    let r = resolve(&at(""), false, &options(&d));
    fails(
        r,
        "E1103",
        &["version 1 of `m`", "the directory", "a/zex.toml:5:5"],
    );
}

/// Each problem has its error code and the place where it is reported.
#[test]
fn what_is_wrong_with_a_directory() {
    let d = dir();
    let top = d.0.join("top");
    let ask = |more: &str| {
        package(&top, "top", "1.0.0", &format!("[dependencies]\n{more}\n"));
        resolve(&top, true, &options(&d))
    };
    let at = |n: &str| d.0.join(n);
    fails(
        ask("a = { path = \"../a\" }"),
        "E1116",
        &["no directory `../a`", "zex.toml:5:5"],
    );
    fs::create_dir(at("a")).unwrap();
    fails(ask("a = { path = \"../a\" }"), "E1116", &["no `zex.toml`"]);
    package(&at("a"), "a", "1.0.0", "");
    fs::remove_file(at("a/src/lib.zex")).unwrap();
    fails(ask("a = { path = \"../a\" }"), "E1116", &["no library"]);
    package(&at("a"), "b", "1.0.0", "[features]\nx = []\n");
    fails(
        ask("a = { path = \"../a\" }"),
        "E1130",
        &["is `b`, not `a`", "zex.toml:5:1"],
    );
    let said = fails(
        ask("b = { path = \"../a\", features = [\"y\", \"z\", \"dep:b\"] }"),
        "E1118",
        &["no feature `y`", "it has `x`"],
    );
    assert_eq!(said.matches("error").count(), 1, "{said}");
    fails(
        ask("b = { path = \"../a\" }\n[dev-dependencies]\nb = { path = \"../c\" }"),
        "E1116",
        &[],
    );
    fails(
        ask("top = { path = \".\" }"),
        "E1115",
        &["`top` needs itself"],
    );
    package(&at("a"), "top", "1.5.0", "");
    fails(
        ask("top = { path = \"../a\" }"),
        "E1103",
        &["the package that is built"],
    );
    for p in ["/tmp", "", "..\\\\a", "\\u0000"] {
        fails(ask(&format!("a = {{ path = \"{p}\" }}")), "E1129", &[]);
    }
    write(&at("a/zex.toml"), &"#".repeat(70_000));
    fails(ask("a = { path = \"../a\" }"), "E1116", &["longer than"]);
    write(&at("a/zex.toml"), "[package]\nname = \"a\"\nx = 1\n");
    fails(ask("a = { path = \"../a\" }"), "E1002", &["a/zex.toml:3:1"]);
    for (link, code) in [
        ("c_sources = [\"../../top/x.c\"]", "E1003"),
        ("c_sources = [\"/etc/x.c\"]", "E1003"),
        ("c_include = [\"..\"]", "E1003"),
        ("libs = [\"-Wl,x\"]", "E1003"),
        ("libs = [\":../x.so\"]", "E1003"),
    ] {
        write(&top.join("x.c"), "");
        package(&at("a"), "a", "1.0.0", &format!("[link]\n{link}\n"));
        fails(ask("a = { path = \"../a\" }"), code, &[]);
    }
    package(&at("a"), "a", "1.0.0", "");
    package(
        &top,
        "top",
        "1.0.0",
        "tier = \"core\"\n[dependencies]\na = { path = \"../a\" }\n",
    );
    let r = resolve(&top, true, &options(&d));
    fails(
        r,
        "E1112",
        &["`a` is of tier `std`, and this package of `core`"],
    );
}

#[test]
fn packages_do_not_need_each_other() {
    let d = dir();
    let dep = |n: &str| format!("[dependencies]\n{n} = {{ path = \"../{n}\" }}\n");
    let at = |n: &str| d.0.join(n);
    package(&at("top"), "top", "1.0.0", &dep("a"));
    package(&at("a"), "a", "1.0.0", &dep("b"));
    package(&at("b"), "b", "1.0.0", &dep("c"));
    package(&at("c"), "c", "1.0.0", &dep("a"));
    let r = resolve(&at("top"), false, &options(&d));
    fails(
        r,
        "E1115",
        &["`a` needs `b` needs `c` needs `a`", "c/zex.toml:5:5"],
    );
}

/// Two packages that enable each other's features one at a time, and an endless chain of
/// packages that each need one more.
#[test]
fn a_graph_ends() {
    let d = dir();
    let at = |n: &str| d.0.join(n);
    let n = 1000;
    let chain = |other: &str, step: usize| {
        let f = |i: usize| format!("f{i} = [\"{other}/f{}\"]\n", (i + step) % n);
        let fs: String = (0..n).map(f).collect();
        format!("[dependencies]\n{other} = {{ path = \"../{other}\" }}\n[features]\n{fs}")
    };
    let first = "[dependencies]\na = { path = \"../a\", features = [\"f0\"] }\n";
    package(&at("top"), "top", "1.0.0", first);
    package(&at("a"), "a", "1.0.0", &chain("b", 0));
    package(&at("b"), "b", "1.0.0", &chain("a", 1));
    let t = std::time::Instant::now();
    let r = resolve(&at("top"), false, &options(&d));
    fails(r, "E1109", &[]);
    println!("features: {:?}", t.elapsed());
    for i in 0..1100 {
        let more = format!("[dependencies]\np{0} = {{ path = \"../p{0}\" }}\n", i + 1);
        package(&at(&format!("p{i}")), &format!("p{i}"), "1.0.0", &more);
    }
    let t = std::time::Instant::now();
    let r = resolve(&at("p0"), false, &options(&d));
    fails(r, "E1109", &["more than 1000 packages"]);
    println!("packages: {:?}", t.elapsed());
}

#[test]
fn what_packages_in_directories_can_do() {
    let d = dir();
    let at = |n: &str| d.0.join(n);
    package(
        &at("top"),
        "top",
        "1.0.0",
        "[dependencies]\na = { path = \"../a\" }\nb = { path = \"../b\" }\n",
    );
    package(&at("a"), "a", "1.0.0", "[link]\nlibs = [\"m\"]\n");
    package(&at("b"), "b", "1.0.0", "");
    write(&at("b/src/deep/x.zex"), "fc f() { unsafe { g() } }\n");
    let mut r = resolve(&at("top"), false, &options(&d)).unwrap_or_else(|e| panic!("{e}"));
    let c = Can {
        c_code: true,
        ..Can::default()
    };
    assert_eq!(r.can, [Can::default(), c, Can::default()]);
    r.scan();
    let u = Can {
        unsafe_code: true,
        ..Can::default()
    };
    assert_eq!(r.can, [Can::default(), c, u]);
}
