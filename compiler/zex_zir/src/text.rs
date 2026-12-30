//! Converts values to strings (spec §1.4, §14): string literals, `{x:spec}`, and
//! the pieces used by the glue. All of it is done by functions in
//! `lib/alloc/text.zex`.

use zex_check::types::{TyId as CTy, STR};
use zex_syntax::ast as a;
use zex_syntax::token::{Align, FmtKind, FormatSpec};

use crate::expr::V;
use crate::fx::*;
use crate::ir::*;

/// Space to reserve for a value in a string that we know nothing about.
const GUESS: usize = 16;

/// Whether `e` only consists of names, their fields, and literals.
fn only_reads(e: &a::Expr) -> bool {
    match &e.kind {
        a::ExprKind::Field { base, .. } => only_reads(base),
        a::ExprKind::Name(_)
        | a::ExprKind::SelfValue
        | a::ExprKind::Int(_)
        | a::ExprKind::Bool(_) => true,
        _ => false,
    }
}

/// Stack space for the pieces of `format_put`, in bytes.
const STACK: u64 = 256;
/// A literal that becomes a `str` is built on the stack if it probably won't need
/// more than this. That way its heap block gets exactly the right size.
const SHORT: usize = 120;

/// A string under construction: a local with the library's `Text`.
#[derive(Clone, Copy)]
pub struct Building(LocalId);

impl<'a, 'p> Fx<'a, 'p> {
    pub fn text_start(&mut self, room: usize) -> Building {
        let it = self.l.int_t();
        let n = Operand::Const(Const::Int(room as i128, IntK::Int), it);
        let Some(t) = self.l.lib_ret("text.new", &[]) else {
            self.l.err("no `text.new` in the library");
            return Building(self.plain(it));
        };
        Building(self.intr("text.new", vec![], vec![n], t))
    }

    /// The same, but using `size` bytes of this frame for as long as they suffice.
    fn text_on_stack(&mut self, size: u64) -> Building {
        let byte = self.l.m.intern(Ty::Int(IntK::U8));
        let raw = self.l.m.intern(Ty::Raw(byte));
        let word = self.l.m.intern(Ty::Int(IntK::U64));
        let at = self.l.m.intern(Ty::Array(word, size / 8));
        let place = self.plain(at);
        let p = self.ref_of(Place::local(place), at, true);
        let p = self.cast(p, raw);
        let it = self.l.int_t();
        let Some(t) = self.l.lib_ret("text.on_stack", &[]) else {
            self.l.err("no `text.on_stack` in the library");
            return Building(self.plain(it));
        };
        let n = Operand::Const(Const::Int(i128::from(size), IntK::Int), it);
        Building(self.intr("text.on_stack", vec![], vec![p, n], t))
    }

    fn text_call(&mut self, b: Building, name: &str, rest: Vec<Operand>, ret: TyId) -> LocalId {
        let t = self.locals[b.0.ix()].ty;
        let mut args = vec![self.ref_of(Place::local(b.0), t, true)];
        args.extend(rest);
        self.intr(name, vec![], args, ret)
    }

    pub fn text_add(&mut self, b: Building, s: Operand) {
        let vt = self.l.void();
        self.text_call(b, "text.add", vec![s], vt);
    }

    pub fn text_const(&mut self, b: Building, s: &str) {
        let st = self.l.str_t();
        self.text_add(b, Operand::Const(Const::Str(s.into()), st));
    }

    pub fn text_end(&mut self, b: Building) -> Operand {
        let st = self.l.str_t();
        let r = self.text_call(b, "text.finish", vec![], st);
        Operand::Copy(Place::local(r))
    }

    /// Appends a value that the library can write without creating a `str` first.
    /// Returns false for any other type.
    pub fn text_direct(&mut self, b: Building, t: TyId, o: Operand) -> bool {
        let it = self.l.int_t();
        let mut rest = Vec::new();
        let (name, o) = match self.l.m.ty(t) {
            Ty::Char => ("text.add_char", o),
            Ty::Int(k) => {
                let signed = k.signed();
                let o = self.widest(t, o);
                let name = if signed {
                    "text.add_int"
                } else {
                    "text.add_uint"
                };
                (name, o)
            }
            x @ (Ty::F32 | Ty::F64) => {
                let single = matches!(x, Ty::F32);
                let ft = self.l.m.intern(Ty::F64);
                let o = if single { self.cast(o, ft) } else { o };
                let bt = self.l.bool_t();
                rest.push(Operand::Const(Const::Bool(single), bt));
                ("text.add_float", o)
            }
            x @ (Ty::Duration | Ty::Size) => {
                let (read, add) = match x {
                    Ty::Size => ("size.to_bytes", "text.add_size"),
                    _ => ("duration.to_ns", "text.add_duration"),
                };
                let n = self.intr(read, vec![t], vec![o], it);
                (add, Operand::Copy(Place::local(n)))
            }
            _ => return false,
        };
        rest.insert(0, o);
        let vt = self.l.void();
        self.text_call(b, name, rest, vt);
        true
    }

    /// Extends an integer to `int`, or to `u64` if it's unsigned.
    fn widest(&mut self, t: TyId, o: Operand) -> Operand {
        let to = match self.l.m.ty(t) {
            Ty::Int(k) if !k.signed() => Ty::Int(IntK::U64),
            _ => Ty::Int(IntK::Int),
        };
        let to = self.l.m.intern(to);
        if to == t {
            o
        } else {
            self.cast(o, to)
        }
    }

    /// The string for a value without parts. With `nested`, a `str` or
    /// `char` gets quotes.
    pub fn simple_text(&mut self, t: TyId, o: Operand, nested: Operand) -> Operand {
        let st = self.l.str_t();
        let it = self.l.int_t();
        let (name, args) = match self.l.m.ty(t).clone() {
            Ty::Void => return Operand::Const(Const::Str("void".into()), st),
            Ty::Bool => ("fmt.bool", vec![o]),
            Ty::Char => ("fmt.char", vec![o, nested]),
            Ty::Str => ("fmt.str", vec![o, nested]),
            Ty::Bytes => ("fmt.bytes", vec![o]),
            Ty::F32 => ("fmt.f32", vec![o]),
            Ty::F64 => ("fmt.f64", vec![o]),
            Ty::Duration | Ty::Size => {
                let (read, show) = match self.l.m.ty(t) {
                    Ty::Size => ("size.to_bytes", "fmt.size"),
                    _ => ("duration.to_ns", "fmt.duration"),
                };
                let n = self.intr(read, vec![t], vec![o], it);
                (show, vec![Operand::Copy(Place::local(n))])
            }
            Ty::Int(k) => {
                let o = self.widest(t, o);
                (if k.signed() { "fmt.int" } else { "fmt.uint" }, vec![o])
            }
            _ => {
                let n = self.l.m.ty_name(t);
                self.l.err(format!("unsupported: the text of a `{n}`"));
                return Operand::Const(Const::Str(String::new()), st);
            }
        };
        let r = self.intr(name, vec![], args, st);
        Operand::Copy(Place::local(r))
    }

    /// The string for a value as shown by `print` and `"{x}"` (spec §14). With
    /// `nested`, strings and chars get quotes.
    pub fn display(&mut self, v: V, nested: bool) -> V {
        let st = self.l.str_t();
        let q = Operand::Const(Const::Bool(nested), self.l.bool_t());
        match self.l.m.ty(v.ty).clone() {
            Ty::Str if !nested => V { cty: STR, ..v },
            x if crate::glue::is_scalar(&x) || matches!(x, Ty::Str | Ty::Bytes) => {
                let t = v.ty;
                let o = self.read(&v);
                match self.simple_text(t, o, q) {
                    Operand::Const(c, _) => self.v_const(c, STR),
                    Operand::Copy(p) | Operand::Move(p) => self.v_place(p, true, STR),
                }
            }
            _ => {
                let t = v.ty;
                let g = self.l.glue(t, GlueKind::ToStr);
                let a = self.borrow(v, false);
                let r = self.temp(st);
                self.call(Callee::Func(g), vec![a, q], Place::local(r), false);
                self.v_place(Place::local(r), true, STR)
            }
        }
    }

    /// Lowers a string literal, including any interpolations.
    pub fn str_lit(&mut self, parts: &'p [a::StrPart], rt: CTy) -> V {
        let mut room = 0;
        let mut need = 0;
        let mut pieces = 0;
        let mut only_str = true;
        let mut after_text = false;
        for part in parts {
            match part {
                a::StrPart::Text(s) => {
                    room += s.len();
                    need += s.len();
                    pieces += usize::from(!s.is_empty() && !after_text);
                    after_text |= !s.is_empty();
                }
                a::StrPart::Interp { expr, format, .. } => {
                    let t = self.ety(expr);
                    let t = self.zty(t);
                    only_str &= format.is_none() && matches!(self.l.m.ty(t), Ty::Str);
                    room += GUESS;
                    need += match self.l.m.ty(t) {
                        Ty::F32 | Ty::F64 => 64,
                        Ty::Int(_) => 20,
                        _ => GUESS,
                    };
                    pieces += 1;
                    after_text = false;
                }
            }
        }
        // One or two strings don't need a `Text`, and neither does a single value.
        let formatted = parts
            .iter()
            .any(|p| matches!(p, a::StrPart::Interp { format, .. } if format.is_some()));
        let built = pieces > 2 || (pieces == 2 && !only_str) || formatted;
        let build = built.then(|| match need <= SHORT {
            true => self.text_on_stack((need + 8).next_multiple_of(8) as u64),
            false => self.text_start(room),
        });
        let mut acc: Option<V> = None;
        let mut text = String::new();
        for part in parts {
            let (expr, format) = match part {
                a::StrPart::Text(s) => {
                    text.push_str(s);
                    continue;
                }
                a::StrPart::Interp { expr, format, .. } => (expr, format),
            };
            if !text.is_empty() {
                let c = self.v_const(Const::Str(std::mem::take(&mut text)), STR);
                acc = self.add_piece(build, acc, c);
            }
            let v = self.expr(expr);
            if v.is_never() {
                return self.v_never(rt);
            }
            if let Some(b) = build {
                if let Some(f) = format {
                    self.add_spec(b, v, f);
                    continue;
                }
                if self.is_direct(v.ty) {
                    let o = self.read(&v);
                    self.text_direct(b, v.ty, o);
                    continue;
                }
            }
            let s = self.display(v, false);
            acc = self.add_piece(build, acc, s);
        }
        if !text.is_empty() || (build.is_none() && acc.is_none()) {
            let c = self.v_const(Const::Str(text), STR);
            acc = self.add_piece(build, acc, c);
        }
        let v = match (build, acc) {
            (None, Some(v)) => v,
            (Some(b), _) => {
                let o = self.text_end(b);
                let st = self.zty(STR);
                match o {
                    Operand::Copy(p) | Operand::Move(p) => self.v_place(p, true, STR),
                    Operand::Const(c, _) => V {
                        ty: st,
                        ..self.v_const(c, STR)
                    },
                }
            }
            (None, None) => self.v_const(Const::Str(String::new()), STR),
        };
        V { cty: rt, ..v }
    }

    fn is_direct(&self, t: TyId) -> bool {
        matches!(
            self.l.m.ty(t),
            Ty::Int(_) | Ty::Char | Ty::F32 | Ty::F64 | Ty::Duration | Ty::Size
        )
    }

    /// `out.put("{a} and {b}")` for a `fmt.Format` (spec §37.3): passes the pieces to
    /// `out` one by one, after evaluating all values. Anything we format here goes on
    /// the stack. `one` puts a piece. Set `copied` if `one` may change what the
    /// pieces are read from.
    pub fn format_put(
        &mut self,
        parts: &'p [a::StrPart],
        copied: bool,
        mut one: impl FnMut(&mut Self, V),
    ) -> bool {
        enum Piece<'p> {
            Const(&'p str),
            /// With its format and maximum size in bytes
            Value(V, Option<&'p FormatSpec>, usize),
            Str(V),
        }
        let mut pieces = Vec::new();
        // The last part that does more than read something.
        let last = parts.iter().rposition(|p| match p {
            a::StrPart::Text(_) => false,
            a::StrPart::Interp { expr, .. } => !only_reads(expr),
        });
        for (i, part) in parts.iter().enumerate() {
            // Anything that comes later could change a value that's left in its place.
            let keep = copied || last.is_some_and(|l| l > i);
            match part {
                a::StrPart::Text(s) => pieces.push(Piece::Const(s)),
                a::StrPart::Interp { expr, format, .. } => {
                    let v = self.expr(expr);
                    if v.is_never() {
                        return false;
                    }
                    let direct = self.is_direct(v.ty);
                    if !direct && format.is_none() {
                        let mut s = self.display(v, false);
                        if keep {
                            s = self.own_temp(s);
                        }
                        pieces.push(Piece::Str(s));
                        continue;
                    }
                    let v = if direct { v } else { self.display(v, false) };
                    let most = format
                        .as_ref()
                        .map_or(0, |f| 4 * f.width.unwrap_or(0) + f.precision.unwrap_or(0));
                    let v = if keep { self.own_temp(v) } else { v };
                    pieces.push(Piece::Value(v, format.as_ref(), most + 70));
                }
            }
        }
        let b = self.text_on_stack(STACK);
        let room = STACK as usize - 8;
        let mut used = 0;
        for piece in pieces {
            let (need, long) = match &piece {
                Piece::Const("") => continue,
                Piece::Const(s) => (s.len(), s.len() > room / 2),
                Piece::Value(_, _, n) => (*n, false),
                Piece::Str(_) => (0, true),
            };
            if used > 0 && (long || used + need > room) {
                let s = self.text_lent(b);
                one(self, s);
                used = 0;
            }
            match piece {
                Piece::Const(s) if long => {
                    let s = self.v_const(Const::Str(s.into()), STR);
                    one(self, s);
                }
                Piece::Const(s) => self.text_const(b, s),
                Piece::Value(v, Some(f), _) => self.add_spec(b, v, f),
                Piece::Value(v, None, _) => {
                    let o = self.read(&v);
                    self.text_direct(b, v.ty, o);
                }
                Piece::Str(s) => one(self, s),
            }
            if !long {
                used += need;
            }
        }
        if used > 0 {
            let s = self.text_lent(b);
            one(self, s);
        }
        true
    }

    fn text_lent(&mut self, b: Building) -> V {
        let st = self.l.str_t();
        let r = self.text_call(b, "text.lent", vec![], st);
        self.v_place(Place::local(r), false, STR)
    }

    fn add_piece(&mut self, build: Option<Building>, acc: Option<V>, s: V) -> Option<V> {
        if let Some(b) = build {
            let o = self.read(&s);
            self.text_add(b, o);
            return None;
        }
        let Some(acc) = acc else {
            return Some(s);
        };
        let st = self.l.str_t();
        let (x, y) = (self.read(&acc), self.read(&s));
        let r = self.intr("str.concat", vec![], vec![x, y], st);
        Some(self.v_place(Place::local(r), true, STR))
    }

    /// `"{x:spec}"` (spec §1.4). Numbers are formatted according to the spec, all other
    /// values are converted to a string and padded.
    fn add_spec(&mut self, b: Building, v: V, sp: &FormatSpec) {
        let (it, bt) = (self.l.int_t(), self.l.bool_t());
        let t = v.ty;
        let (name, mut args) = match self.l.m.ty(t).clone() {
            Ty::Int(k) => {
                let o = self.read(&v);
                let o = self.widest(t, o);
                let name = if k.signed() {
                    "text.spec_int"
                } else {
                    "text.spec_uint"
                };
                (name, vec![o])
            }
            x @ (Ty::F32 | Ty::F64) => {
                let single = matches!(x, Ty::F32);
                let o = self.read(&v);
                let ft = self.l.m.intern(Ty::F64);
                let o = if single { self.cast(o, ft) } else { o };
                let single = Operand::Const(Const::Bool(single), bt);
                ("text.spec_float", vec![o, single])
            }
            _ => {
                let s = self.display(v, false);
                ("text.spec_str", vec![self.read(&s)])
            }
        };
        // Must match `spec_of` in lib/alloc/text.zex, which unpacks this.
        let kind = match sp.kind {
            Some(FmtKind::LowerHex) => 'x',
            Some(FmtKind::UpperHex) => 'X',
            Some(FmtKind::Binary) => 'b',
            Some(FmtKind::Octal) => 'o',
            Some(FmtKind::Exp) => 'e',
            None => '\0',
        };
        let align = match sp.align {
            Some(Align::Left) => '<',
            Some(Align::Right) => '>',
            Some(Align::Center) => '^',
            None => '\0',
        };
        let how = i128::from(kind as u32)
            | i128::from(align as u32) << 8
            | i128::from(sp.plus) << 16
            | i128::from(sp.zero) << 17;
        let ct = self.l.m.intern(Ty::Char);
        args.push(Operand::Const(Const::Char(sp.fill), ct));
        for n in [
            how,
            sp.width.map_or(0, |n| n as i128),
            sp.precision.map_or(-1, |n| n as i128),
        ] {
            args.push(Operand::Const(Const::Int(n, IntK::Int), it));
        }
        let vt = self.l.void();
        self.text_call(b, name, args, vt);
    }
}
