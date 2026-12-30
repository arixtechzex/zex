//! `zex check --format json`.

use std::process::Command;

fn check(dir: &std::path::Path, args: &[&str]) -> (Option<i32>, String, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_zex"))
        .args(["check", "--format", "json"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    let s = |b| String::from_utf8(b).unwrap();
    (o.status.code(), s(o.stdout), s(o.stderr))
}

#[test]
fn one_object_for_each() {
    let dir = std::env::temp_dir().join(format!("zex-m5-json-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let src = "fc f() {}\nfc main() {\n    fix ă: int = \"a\\\"b\\t\"\n    fix _y = ă\n    fix z = 1\n}\n";
    std::fs::write(dir.join("a.zex"), src).unwrap();
    let want = r#"{"level":"error","code":"E0401","message":"mismatched types","label":"expected int, found str","file":"a.zex","line":3,"column":18,"end_line":3,"end_column":26,"notes":[],"help":"convert with `\"a\\\"b\\t\".to_int()`"}
{"level":"warning","code":"W0002","message":"unused variable","label":"unused variable `z`","file":"a.zex","line":5,"column":9,"end_line":5,"end_column":10,"notes":[],"help":null}
"#;
    assert_eq!(
        check(&dir, &["a.zex"]),
        (Some(2), want.into(), String::new())
    );
    let (code, out, err) = check(&dir, &["no\u{1}\"such.zex"]);
    let want = "{\"level\":\"error\",\"code\":null,\"message\":\"no\\u0001\\\"such.zex does not exist\",\"help\":null}\n";
    assert_eq!((code, &*out, &*err), (Some(2), want, ""));
    std::fs::write(dir.join("a.zex"), "fc main() {}\n").unwrap();
    assert_eq!(
        check(&dir, &["a.zex"]),
        (Some(0), String::new(), String::new())
    );
    let o = Command::new(env!("CARGO_BIN_EXE_zex"))
        .args(["check", "--format", "xml", "a.zex"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
}
