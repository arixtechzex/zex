//! `examples/pkg_demo` uses two packages from git, one of them with C code. A second build works
//! offline, and building in another directory gives an identical program.

use std::path::{Path, PathBuf};
use std::process::Command;

fn run(c: &mut Command) -> String {
    let o = c.output().unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(o.status.success(), "{c:?}: {err}");
    String::from_utf8(o.stdout).unwrap()
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let (p, q) = (e.path(), to.join(e.file_name()));
        match p.is_dir() {
            true if e.file_name() == "target" => {}
            true => copy(&p, &q),
            false => drop(std::fs::copy(p, q).unwrap()),
        }
    }
}

#[test]
fn two_packages_from_git() {
    let demo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/pkg_demo");
    let tmp = std::env::temp_dir().join(format!("zex-m5-demo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    run(Command::new("sh").arg(demo.join("repos.sh")).arg(&tmp));
    let zex = |dir: &Path, args: &[&str]| {
        run(Command::new(env!("CARGO_BIN_EXE_zex"))
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", tmp.join("gitconfig"))
            .env("ZEX_HOME", tmp.join("home"))
            .env_remove("ZEX_TARGET_DIR"))
    };
    let built = |dir: PathBuf, args: &[&str]| {
        copy(&demo.join("app"), &dir);
        let lock = std::fs::read(dir.join("zex.lock")).unwrap();
        zex(&dir, args);
        assert!(lock == std::fs::read(dir.join("zex.lock")).unwrap());
        let exe = dir.join("target/release/pkg_demo");
        let want = std::fs::read_to_string(demo.join("app/expected.txt")).unwrap();
        assert_eq!(run(&mut Command::new(&exe)), want);
        std::fs::read(exe).unwrap()
    };
    let a = built(tmp.join("one"), &["build", "--release", "--locked"]);
    // Keep only what is in `home`.
    std::fs::remove_dir_all(tmp.join("zex")).unwrap();
    let offline = ["build", "--release", "--locked", "--offline"];
    let b = built(tmp.join("another/place"), &offline);
    assert!(a == b, "the two programs are not the same");
    let _ = std::fs::remove_dir_all(&tmp);
}
