//! Prints the two character tables: `rustc -O unitab.rs && ./unitab numbers|hidden`.
//! They must match the Unicode data of the Rust toolchain that builds the reference compiler.
fn main() {
    let which = std::env::args().nth(1).unwrap_or_default();
    let (name, f): (_, fn(char) -> bool) = match &*which {
        "numbers" => ("NUMBERS", |c| c.is_numeric()),
        _ => ("HIDDEN", |c| c.escape_debug().to_string().starts_with("\\u")),
    };
    let (mut on, mut v) = (false, vec![]);
    for n in 0x80..=0x110000u32 {
        // Code points that are not characters do not end a run.
        let x = match char::from_u32(n) {
            Some(c) => f(c),
            None => on && n < 0x110000,
        };
        if x != on {
            v.push(n);
            on = x;
        }
    }
    println!("static {name}: [int; {}] = [", v.len());
    let mut l = String::from("   ");
    for n in &v {
        let s = format!(" {n},");
        if l.len() + s.len() > 100 {
            println!("{l}");
            l = String::from("   ");
        }
        l += &s;
    }
    println!("{l}\n]");
}
