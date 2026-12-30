//! JSON (RFC 8259). Strict and with limits, because we don't trust the input.

use std::collections::BTreeMap;
use std::fmt::Write;

/// Maximum nesting depth of arrays and objects.
pub const MAX_DEPTH: usize = 64;
/// Maximum number of values in a text. A value can take up many times the two bytes
/// it takes to write one.
pub const MAX_VALUES: usize = 1 << 20;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    /// A number with a fraction or exponent, or one too large for `Int`.
    Float(f64),
    Str(String),
    List(Vec<Value>),
    /// By name, since the order in the text has no meaning.
    Map(BTreeMap<String, Value>),
}

impl Value {
    /// A member of an object. `null` counts as missing.
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Map(m) => m.get(key).filter(|v| **v != Value::Null),
            _ => None,
        }
    }

    /// The member at the end of a path of names.
    pub fn at(&self, path: &[&str]) -> Option<&Value> {
        path.iter().try_fold(self, |v, k| v.get(k))
    }

    pub fn str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn int(&self) -> Option<i64> {
        match self {
            Value::Int(n) => Some(*n),
            _ => None,
        }
    }

    pub fn list(&self) -> Option<&[Value]> {
        match self {
            Value::List(v) => Some(v),
            _ => None,
        }
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Value {
        Value::Bool(b)
    }
}

impl From<i64> for Value {
    fn from(n: i64) -> Value {
        Value::Int(n)
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Value {
        Value::Str(s.into())
    }
}

impl From<String> for Value {
    fn from(s: String) -> Value {
        Value::Str(s)
    }
}

impl From<Vec<Value>> for Value {
    fn from(v: Vec<Value>) -> Value {
        Value::List(v)
    }
}

/// An object.
pub fn map<const N: usize>(members: [(&str, Value); N]) -> Value {
    Value::Map(members.map(|(k, v)| (k.to_string(), v)).into())
}

/// Parses a single value, optionally surrounded by whitespace. The error says
/// what's wrong and at which byte, but doesn't quote the text.
pub fn parse(text: &[u8]) -> Result<Value, String> {
    let s = match std::str::from_utf8(text) {
        Ok(s) => s,
        Err(e) => return Err(format!("not UTF-8 at byte {}", e.valid_up_to())),
    };
    let mut p = Parser {
        s,
        i: 0,
        depth: 0,
        left: MAX_VALUES,
    };
    let v = p.value().and_then(|v| {
        p.blanks();
        match p.peek() {
            None => Ok(v),
            Some(_) => Err("text after the value"),
        }
    });
    v.map_err(|e| format!("{e} at byte {}", p.i))
}

struct Parser<'a> {
    s: &'a str,
    /// Always at the start of a character.
    i: usize,
    depth: usize,
    left: usize,
}

type Res<T> = Result<T, &'static str>;

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.as_bytes().get(self.i).copied()
    }

    fn blanks(&mut self) {
        while let Some(b' ' | b'\t' | b'\r' | b'\n') = self.peek() {
            self.i += 1;
        }
    }

    fn eat(&mut self, b: u8) -> bool {
        let yes = self.peek() == Some(b);
        self.i += usize::from(yes);
        yes
    }

    fn value(&mut self) -> Res<Value> {
        self.left = self.left.checked_sub(1).ok_or("too many values")?;
        self.blanks();
        match self.peek() {
            Some(b'{') => self.nested(Self::object),
            Some(b'[') => self.nested(Self::array),
            Some(b'"') => Ok(Value::Str(self.string()?)),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => {
                let rest = self.s.get(self.i..).unwrap_or("");
                for (word, v) in [
                    ("null", Value::Null),
                    ("true", Value::Bool(true)),
                    ("false", Value::Bool(false)),
                ] {
                    if rest.starts_with(word) {
                        self.i += word.len();
                        return Ok(v);
                    }
                }
                Err("a value was expected")
            }
            None => Err("the text ends too early"),
        }
    }

    fn nested(&mut self, f: fn(&mut Self) -> Res<Value>) -> Res<Value> {
        if self.depth == MAX_DEPTH {
            return Err("nested too deep");
        }
        self.depth += 1;
        self.i += 1;
        let v = f(self)?;
        self.depth -= 1;
        Ok(v)
    }

    fn array(&mut self) -> Res<Value> {
        let mut v = Vec::new();
        self.blanks();
        if self.eat(b']') {
            return Ok(Value::List(v));
        }
        loop {
            v.push(self.value()?);
            self.blanks();
            if self.eat(b']') {
                return Ok(Value::List(v));
            }
            if !self.eat(b',') {
                return Err("`,` or `]` was expected");
            }
        }
    }

    fn object(&mut self) -> Res<Value> {
        let mut m = BTreeMap::new();
        self.blanks();
        if self.eat(b'}') {
            return Ok(Value::Map(m));
        }
        loop {
            self.blanks();
            if self.peek() != Some(b'"') {
                return Err("a name in quotes was expected");
            }
            let key = self.string()?;
            self.blanks();
            if !self.eat(b':') {
                return Err("`:` was expected");
            }
            // Two parsers could pick different ones.
            if m.insert(key, self.value()?).is_some() {
                return Err("the same name twice in an object");
            }
            self.blanks();
            if self.eat(b'}') {
                return Ok(Value::Map(m));
            }
            if !self.eat(b',') {
                return Err("`,` or `}` was expected");
            }
        }
    }

    fn string(&mut self) -> Res<String> {
        self.i += 1;
        let mut out = String::new();
        loop {
            let from = self.i;
            while !matches!(self.peek(), None | Some(b'"' | b'\\' | 0..=0x1f)) {
                self.i += 1;
            }
            out.push_str(self.s.get(from..self.i).unwrap_or(""));
            match self.peek() {
                Some(b'"') => {
                    self.i += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.i += 1;
                    out.push(self.escape()?);
                }
                Some(_) => return Err("a control character in a string"),
                None => return Err("a string without its end"),
            }
        }
    }

    fn escape(&mut self) -> Res<char> {
        let c = match self.peek() {
            Some(b'"') => '"',
            Some(b'\\') => '\\',
            Some(b'/') => '/',
            Some(b'b') => '\u{8}',
            Some(b'f') => '\u{c}',
            Some(b'n') => '\n',
            Some(b'r') => '\r',
            Some(b't') => '\t',
            Some(b'u') => {
                self.i += 1;
                let first = self.hex4()?;
                if (0xd800..0xdc00).contains(&first) {
                    let back = self.i;
                    if self.eat(b'\\') && self.eat(b'u') {
                        let second = self.hex4()?;
                        if (0xdc00..0xe000).contains(&second) {
                            let c = 0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00);
                            return Ok(char::from_u32(c).unwrap_or('\u{fffd}'));
                        }
                    }
                    self.i = back;
                }
                // Half of a surrogate pair. Editors can send one, and we have to count it as one
                // UTF-16 unit. Otherwise all positions after it would be wrong.
                return Ok(char::from_u32(first).unwrap_or('\u{fffd}'));
            }
            _ => return Err("an unknown escape in a string"),
        };
        self.i += 1;
        Ok(c)
    }

    fn hex4(&mut self) -> Res<u32> {
        let d = self.s.get(self.i..self.i + 4).unwrap_or("");
        if d.len() != 4 || !d.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("four hex digits were expected");
        }
        self.i += 4;
        u32::from_str_radix(d, 16).map_err(|_| "four hex digits were expected")
    }

    fn digits(&mut self) -> Res<()> {
        let from = self.i;
        while let Some(b'0'..=b'9') = self.peek() {
            self.i += 1;
        }
        match self.i > from {
            true => Ok(()),
            false => Err("a digit was expected"),
        }
    }

    fn number(&mut self) -> Res<Value> {
        let from = self.i;
        self.eat(b'-');
        if !self.eat(b'0') {
            self.digits()?;
        } else if let Some(b'0'..=b'9') = self.peek() {
            return Err("a number starts with 0");
        }
        let mut whole = true;
        if self.eat(b'.') {
            whole = false;
            self.digits()?;
        }
        if self.eat(b'e') || self.eat(b'E') {
            whole = false;
            let _ = self.eat(b'+') || self.eat(b'-');
            self.digits()?;
        }
        let text = self.s.get(from..self.i).unwrap_or("");
        if let Some(n) = text.parse().ok().filter(|_| whole) {
            return Ok(Value::Int(n));
        }
        match text.parse::<f64>() {
            Ok(x) if x.is_finite() => Ok(Value::Float(x)),
            _ => Err("a number out of range"),
        }
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Null => f.write_str("null"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Int(n) => write!(f, "{n}"),
            Value::Float(x) if x.is_finite() => write!(f, "{x:e}"),
            Value::Float(_) => f.write_str("null"),
            Value::Str(s) => quote(s, f),
            Value::List(v) => {
                f.write_char('[')?;
                for (i, x) in v.iter().enumerate() {
                    if i > 0 {
                        f.write_char(',')?;
                    }
                    x.fmt(f)?;
                }
                f.write_char(']')
            }
            Value::Map(m) => {
                f.write_char('{')?;
                for (i, (k, x)) in m.iter().enumerate() {
                    if i > 0 {
                        f.write_char(',')?;
                    }
                    quote(k, f)?;
                    f.write_char(':')?;
                    x.fmt(f)?;
                }
                f.write_char('}')
            }
        }
    }
}

fn quote(s: &str, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.write_char('"')?;
    let mut from = 0;
    for (i, b) in s.bytes().enumerate() {
        if b >= 0x20 && b != b'"' && b != b'\\' {
            continue;
        }
        f.write_str(s.get(from..i).unwrap_or(""))?;
        from = i + 1;
        match b {
            b'"' => f.write_str("\\\"")?,
            b'\\' => f.write_str("\\\\")?,
            b'\n' => f.write_str("\\n")?,
            b'\r' => f.write_str("\\r")?,
            b'\t' => f.write_str("\\t")?,
            _ => write!(f, "\\u{b:04x}")?,
        }
    }
    f.write_str(s.get(from..).unwrap_or(""))?;
    f.write_char('"')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(s: &str) -> Value {
        parse(s.as_bytes()).unwrap()
    }

    #[test]
    fn values_come_back_as_written() {
        for s in [
            "null",
            "true",
            "false",
            "0",
            "-12",
            "9223372036854775807",
            "[]",
            "{}",
            r#"[1,[2,{"a":null}],"x"]"#,
            r#"{"a":1,"b":{"c":[true]}}"#,
            r#""a\"b\\c\nd\r\t\u0001\u001f é 😀""#,
        ] {
            assert_eq!(ok(s).to_string(), s);
        }
        assert_eq!(
            ok(" { \"a\" :\t[ 1 , 2 ]\r\n} ").to_string(),
            r#"{"a":[1,2]}"#
        );
    }

    #[test]
    fn numbers() {
        assert_eq!(ok("1.5"), Value::Float(1.5));
        assert_eq!(ok("1e3"), Value::Float(1000.0));
        assert_eq!(ok("-0"), Value::Int(0));
        assert_eq!(
            ok("9223372036854775808"),
            Value::Float(9223372036854775808.0)
        );
        assert_eq!(ok(&ok("-2.5e-7").to_string()), Value::Float(-2.5e-7));
        for s in [
            "01", "-", "+1", "1.", ".5", "1e", "1e+", "0x1", "1e999", "NaN", "- 1",
        ] {
            assert!(parse(s.as_bytes()).is_err(), "{s}");
        }
    }

    #[test]
    fn escapes_and_halves_of_pairs() {
        assert_eq!(ok(r#""\ud83d\ude00\/\b\f""#), Value::from("😀/\u{8}\u{c}"));
        assert_eq!(ok(r#""\ud83d""#), Value::from("\u{fffd}"));
        assert_eq!(ok(r#""\ude00\ud83dx""#), Value::from("\u{fffd}\u{fffd}x"));
        assert_eq!(ok(r#""\ud83d\u0041""#), Value::from("\u{fffd}A"));
        for s in [
            r#""\x""#,
            r#""\u12""#,
            r#""\u12g4""#,
            r#""\u+123""#,
            "\"\u{1}\"",
            "\"a",
            "\"\\",
        ] {
            assert!(parse(s.as_bytes()).is_err(), "{s}");
        }
        assert!(parse("\"\\u12é\"".as_bytes()).is_err());
    }

    #[test]
    fn what_is_not_json_is_refused() {
        for s in [
            "",
            " ",
            "[",
            "[1",
            "[1,]",
            "[1 2]",
            "{",
            "{\"a\"}",
            "{\"a\":1,}",
            "{a:1}",
            "nul",
            "1 2",
            "{\"a\":1,\"a\":2}",
            "'a'",
            "// x\n1",
            "]",
        ] {
            assert!(parse(s.as_bytes()).is_err(), "{s}");
        }
        assert_eq!(parse(b"[\"\xff\"]").unwrap_err(), "not UTF-8 at byte 2");
    }

    #[test]
    fn limits_of_depth_and_number() {
        let deep = |n: usize| "[".repeat(n) + &"]".repeat(n);
        assert!(parse(deep(MAX_DEPTH).as_bytes()).is_ok());
        let e = parse(deep(MAX_DEPTH + 1).as_bytes()).unwrap_err();
        assert!(e.starts_with("nested too deep"), "{e}");
        assert!(parse("[".repeat(1 << 20).as_bytes()).is_err());
        let many = |n: usize| format!("[{}0]", "0,".repeat(n - 2));
        assert!(parse(many(MAX_VALUES).as_bytes()).is_ok());
        let e = parse(many(MAX_VALUES + 1).as_bytes()).unwrap_err();
        assert!(e.starts_with("too many values"), "{e}");
    }
}
