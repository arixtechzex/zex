//! Integer constant expressions in C: `enum` values, array lengths, macros. Nothing
//! gets executed. Anything we aren't sure about is an error, and the C compiler is
//! asked to confirm the rest.

use crate::lex::Kind;
use crate::parse::{starts_type, Parser};
use crate::types::{Num, Ty};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Val {
    pub v: i128,
    pub n: Num,
}

type R<T> = Result<T, String>;

const INT: Num = Num::Int;

fn no<T>(why: &str) -> R<T> {
    Err(why.into())
}

fn int(v: bool) -> Val {
    Val {
        v: i128::from(v),
        n: INT,
    }
}

/// Larger types come later, and unsigned ones after signed ones.
const RANKS: [Num; 6] = [
    Num::Int,
    Num::UInt,
    Num::Long,
    Num::ULong,
    Num::LongLong,
    Num::ULongLong,
];

/// Types smaller than `int` are promoted to `int`.
fn widened(a: Val) -> Val {
    let n = if a.n.info().2 < 4 { INT } else { a.n };
    Val { v: a.v, n }
}

/// Wraps a value that's out of range for an unsigned type. For signed types there's
/// no rule that always holds.
fn fit(v: i128, n: Num) -> R<Val> {
    let wraps = n.sign() == Some(false);
    match n.fits(v) {
        true => Ok(Val { v, n }),
        false if wraps => Ok(Val {
            v: v.rem_euclid(1 << (n.info().2 * 8)),
            n,
        }),
        false => no("a number outside its type"),
    }
}

/// Converts both to the type in which they're computed.
fn both(a: Val, b: Val) -> R<(Val, Val)> {
    let (a, b) = (widened(a), widened(b));
    let rank = |n| RANKS.iter().position(|r| *r == n).unwrap_or(0);
    let mut n = RANKS[rank(a.n).max(rank(b.n))];
    // `long long` with `unsigned long`: neither can hold the other.
    let un = |x: Val| x.n.sign() == Some(false);
    if n == Num::LongLong && (un(a) || un(b)) && (a.n.info().2 == 8 && b.n.info().2 == 8) {
        n = Num::ULongLong;
    }
    Ok((fit(a.v, n)?, fit(b.v, n)?))
}

fn binary(op: &str, a: Val, b: Val) -> R<Val> {
    if matches!(op, "<<" | ">>") {
        let (a, b) = (widened(a), widened(b));
        let bits = i128::from(a.n.info().2) * 8;
        if a.v < 0 || !(0..bits).contains(&b.v) {
            return no("a shift that C does not define");
        }
        return match op {
            "<<" => {
                let v = a.v << b.v;
                // `1 << 31`: all compilers shift into the sign bit.
                let sign = a.n.sign() == Some(true) && v >> bits == 0 && v >> (bits - 1) == 1;
                fit(if sign { v - (1 << bits) } else { v }, a.n)
            }
            _ => fit(a.v >> b.v, a.n),
        };
    }
    let (a, b) = both(a, b)?;
    let (x, y, n) = (a.v, b.v, a.n);
    match op {
        "*" => fit(x.wrapping_mul(y), n),
        "/" | "%" if y == 0 => no("a division by zero"),
        "/" => fit(x / y, n),
        "%" => fit(x % y, n),
        "+" => fit(x + y, n),
        "-" => fit(x - y, n),
        "&" => fit(x & y, n),
        "^" => fit(x ^ y, n),
        "|" => fit(x | y, n),
        "<" => Ok(int(x < y)),
        ">" => Ok(int(x > y)),
        "<=" => Ok(int(x <= y)),
        ">=" => Ok(int(x >= y)),
        "==" => Ok(int(x == y)),
        "!=" => Ok(int(x != y)),
        "&&" => Ok(int(x != 0 && y != 0)),
        _ => Ok(int(x != 0 || y != 0)),
    }
}

fn level(op: &str) -> Option<u8> {
    Some(match op {
        "||" => 1,
        "&&" => 2,
        "|" => 3,
        "^" => 4,
        "&" => 5,
        "==" | "!=" => 6,
        "<" | ">" | "<=" | ">=" => 7,
        "<<" | ">>" => 8,
        "+" | "-" => 9,
        "*" | "/" | "%" => 10,
        _ => return None,
    })
}

/// `0x1Full`. Characters like `'a'` are handled separately.
pub fn number(text: &str) -> R<Val> {
    let t = text.replace('\'', "").to_ascii_lowercase();
    let (digits, base) = match t.strip_prefix("0x") {
        Some(d) => (d, 16),
        None => match t.strip_prefix("0b") {
            Some(d) => (d, 2),
            None if t.len() > 1 && t.starts_with('0') => (&t[1..], 8),
            None => (&t[..], 10),
        },
    };
    let n = digits.find(['u', 'l']).unwrap_or(digits.len());
    let (digits, suffix) = digits.split_at(n);
    let (un, long) = match suffix {
        "" => (false, 0),
        "u" => (true, 0),
        "l" => (false, 1),
        "ul" | "lu" => (true, 1),
        "ll" => (false, 2),
        "ull" | "llu" => (true, 2),
        _ => return no("a number that is not read"),
    };
    let digits = if digits.is_empty() && base == 8 {
        "0"
    } else {
        digits
    };
    // `from_str_radix` accepts a sign, but the text of a number never has one.
    let v = match u64::from_str_radix(digits, base) {
        Ok(v) if !digits.starts_with('+') => i128::from(v),
        _ => return no("a number that is not read"),
    };
    // Pick the first type that fits. Without a `u` suffix that's a signed one,
    // although for bases other than ten an unsigned type is fine too.
    let ok = |n: &&Num| {
        let i = RANKS.iter().position(|r| r == *n).unwrap_or(0);
        let no_sign = i % 2 == 1;
        i / 2 >= long && n.fits(v) && if no_sign { un || base != 10 } else { !un }
    };
    match RANKS.iter().find(ok) {
        Some(n) => Ok(Val { v, n: *n }),
        None => no("a number that is too large"),
    }
}

impl Parser<'_, '_> {
    /// Parses a constant expression. After an error, everything but the position is as before.
    pub fn value(&mut self) -> R<Val> {
        let state = (self.depth, self.params);
        let bad = self.bad.clone();
        self.constant().inspect_err(|_| {
            (self.depth, self.params) = state;
            self.bad = bad;
        })
    }

    /// Parses a constant expression up to the first token that isn't part of it.
    fn constant(&mut self) -> R<Val> {
        self.enter()?;
        let mut v = self.level(1)?;
        if self.eat("?") {
            let a = self.constant()?;
            self.expect(":")?;
            let b = self.constant()?;
            let (a, b) = both(a, b)?;
            v = if v.v != 0 { a } else { b };
        }
        self.leave();
        Ok(v)
    }

    /// Parses operators with a precedence of at least `least`.
    fn level(&mut self, least: u8) -> R<Val> {
        let mut a = self.unary()?;
        while let Some(t) = self.peek().filter(|t| t.kind == Kind::Punct) {
            let op = t.shown();
            let Some(l) = level(&op).filter(|l| *l >= least) else {
                break;
            };
            self.eat(&op);
            let b = self.level(l + 1)?;
            a = binary(&op, a, b)?;
        }
        Ok(a)
    }

    fn unary(&mut self) -> R<Val> {
        self.enter()?;
        let v = self.unary_()?;
        self.leave();
        Ok(v)
    }

    fn unary_(&mut self) -> R<Val> {
        if self.eat("-") {
            let a = widened(self.unary()?);
            return fit(-a.v, a.n);
        }
        if self.eat("+") {
            return Ok(widened(self.unary()?));
        }
        if self.eat("~") {
            let a = widened(self.unary()?);
            return fit(!a.v, a.n);
        }
        if self.eat("!") {
            return Ok(int(self.unary()?.v == 0));
        }
        if self.eat("(") {
            if !self.type_here() {
                let v = self.constant()?;
                self.expect(")")?;
                return Ok(v);
            }
            let ty = self.type_name()?;
            let to = match self.u.types.get(ty) {
                Ty::Num(n) | Ty::Fixed(_, n) if n.sign().is_some() || *n == Num::Char => *n,
                _ => return no("a value that is not a whole number"),
            };
            let a = self.unary()?;
            return fit(a.v, to);
        }
        let Some(t) = self.peek() else {
            return self.expected("a value");
        };
        match t.kind {
            Kind::Num => {
                self.skip_one();
                number(&t.shown())
            }
            Kind::Char => {
                self.skip_one();
                character(t.text)
            }
            Kind::Ident => {
                let w = t.shown();
                if matches!(&w[..], "sizeof" | "_Alignof" | "alignof" | "__alignof__") {
                    self.skip_one();
                    self.expect("(")?;
                    if !self.type_here() {
                        return no("`sizeof` of a value");
                    }
                    let ty = self.type_name()?;
                    let (size, align) = self.u.layout(ty)?;
                    let v = if &w[..] == "sizeof" { size } else { align };
                    return fit(i128::from(v), Num::ULong);
                }
                match self.u.consts.get(&w[..]) {
                    Some(v) => {
                        let v = *v;
                        self.skip_one();
                        fit(v.v, v.n)
                    }
                    None => Err(format!("`{w}` is not a number")),
                }
            }
            _ => no("it is not a whole number"),
        }
    }

    fn type_here(&self) -> bool {
        self.word()
            .is_some_and(|w| starts_type(w) || self.u.typedefs.contains_key(w))
    }
}

/// `'a'`, `'\n'`: a single ASCII character.
fn character(t: &[u8]) -> R<Val> {
    let c = match t {
        [b'\'', c, b'\''] if c.is_ascii() => *c,
        [b'\'', b'\\', c, b'\''] => match c {
            b'n' => b'\n',
            b't' => b'\t',
            b'r' => b'\r',
            b'0' => 0,
            b'\\' | b'\'' | b'"' => *c,
            _ => return no("a character that is not read"),
        },
        _ => return no("a character that is not read"),
    };
    Ok(Val {
        v: i128::from(c),
        n: INT,
    })
}
