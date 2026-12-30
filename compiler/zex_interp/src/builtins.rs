//! Builtin functions (`print`, `std.*`) and methods of builtin types (spec §14).

use std::io::BufRead;
use std::rc::Rc;

use zex_check::program::{DefKind, Shape};
use zex_check::types::{IntK, TyId};

use crate::seq::{Lock, Part, RKind, SeqState};
use crate::value::{slot, AdtObj, MapData, MapObj, Value};
use crate::{Interp, R};

const MODIFY_WHILE_ITERATING: &str = "cannot modify a collection while iterating over it";

fn arg(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::Void)
}

/// Wraps `v` to the width of `k`, in two's complement.
fn wrap(v: i128, k: IntK) -> i128 {
    let bits = k.bits();
    let m = 1i128 << bits;
    let r = v.rem_euclid(m);
    if k.signed() && r > k.max() {
        r - m
    } else {
        r
    }
}

impl<'p> Interp<'p> {
    fn int_result(&mut self, v: Option<i128>, k: IntK) -> R<Value> {
        match v {
            Some(n) if k.fits(n) => Ok(Value::Int(n, k)),
            _ => self.panic("integer overflow"),
        }
    }

    fn check_list_free(&mut self, l: &crate::value::ListObj) -> R<()> {
        if l.iterating.get() > 0 {
            return self.panic(MODIFY_WHILE_ITERATING);
        }
        Ok(())
    }

    fn check_map_free(&mut self, m: &MapObj) -> R<()> {
        if m.iterating.get() > 0 {
            return self.panic(MODIFY_WHILE_ITERATING);
        }
        Ok(())
    }

    pub fn index_panic<T>(&mut self, i: i128, len: usize) -> R<T> {
        self.panic(format!("index out of range: index {i}, length {len}"))
    }

    // ---- functions

    /// Calls a builtin free function. Omitted arguments are `Value::Void`.
    pub fn call_builtin_fn(&mut self, name: &str, args: Vec<Value>) -> R<Value> {
        let a0 = arg(&args, 0);
        let f = |v: &Value| match v {
            Value::Float(f, _) => *f,
            Value::Int(n, _) => *n as f64,
            _ => 0.0,
        };
        Ok(match name {
            "Cell" => {
                self.untemp(&a0);
                Value::cell(a0)
            }
            "print" => {
                let s = self.display(&a0)?;
                self.write_out(&s);
                self.write_out("\n");
                Value::Void
            }
            "eprint" => {
                let s = self.display(&a0)?;
                self.write_err(&format!("{s}\n"));
                Value::Void
            }
            "panic" | "test.fail" => return self.panic(a0.as_str().to_string()),
            "assert" => {
                if !a0.as_bool() {
                    return match arg(&args, 1) {
                        Value::Str(m) => self.panic(format!("assertion failed: {m}")),
                        _ => self.panic("assertion failed"),
                    };
                }
                Value::Void
            }
            "assert_eq" => {
                let b = arg(&args, 1);
                if !self.values_eq(&a0, &b)? {
                    let x = self.show(&a0, true)?;
                    let y = self.show(&b, true)?;
                    return self.panic(format!("assertion failed: {x} != {y}"));
                }
                Value::Void
            }
            "error" => self.simple_error(&a0.as_str()),
            "Size.zero" => Value::Size(0),
            "math.sqrt" => Value::Float(f(&a0).sqrt(), false),
            "math.sin" => Value::Float(f(&a0).sin(), false),
            "math.cos" => Value::Float(f(&a0).cos(), false),
            "math.tan" => Value::Float(f(&a0).tan(), false),
            "math.ln" => Value::Float(f(&a0).ln(), false),
            "math.log10" => Value::Float(f(&a0).log10(), false),
            "math.exp" => Value::Float(f(&a0).exp(), false),
            "math.pow" => Value::Float(f(&a0).powf(f(&arg(&args, 1))), false),
            "math.pi" => Value::Float(std::f64::consts::PI, false),
            "math.e" => Value::Float(std::f64::consts::E, false),
            "io.read_line" => {
                self.flush();
                let mut b = Vec::new();
                match std::io::stdin().lock().read_until(b'\n', &mut b) {
                    Ok(0) | Err(_) => Value::None,
                    Ok(_) => {
                        let mut line = lossy(&b);
                        if line.ends_with('\n') {
                            line.pop();
                            if line.ends_with('\r') {
                                line.pop();
                            }
                        }
                        Value::str(&line)
                    }
                }
            }
            "io.read_file" => {
                let path = a0.as_str();
                match std::fs::read(&*path) {
                    Ok(b) => match String::from_utf8(b) {
                        Ok(s) => Value::str(&s),
                        Err(_) => {
                            let shown = self.shown(&path, false)?;
                            self.fail_simple(&format!("{shown}: file is not valid UTF-8"))
                        }
                    },
                    Err(e) => {
                        let shown = self.shown(&path, false)?;
                        self.fail_simple(&format!("cannot read {shown}: {}", io_msg(&e)))
                    }
                }
            }
            "io.write_file" => {
                let path = a0.as_str();
                let content = arg(&args, 1).as_str();
                match std::fs::write(&*path, content.as_bytes()) {
                    Ok(()) => Value::Void,
                    Err(e) => {
                        let shown = self.shown(&path, false)?;
                        self.fail_simple(&format!("cannot write {shown}: {}", io_msg(&e)))
                    }
                }
            }
            "env.args" => Value::list(self.args.iter().map(|s| Value::str(s)).collect()),
            "env.get" => match std::env::var(&*a0.as_str()) {
                Ok(v) => Value::str(&v),
                Err(_) => Value::None,
            },
            "time.now_ms" => {
                let ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as i128)
                    .unwrap_or(0);
                Value::int(ms)
            }
            "time.sleep" => {
                if let Value::Duration(ns) = a0 {
                    if ns > 0 {
                        self.flush();
                        std::thread::sleep(std::time::Duration::from_nanos(ns as u64));
                    }
                }
                Value::Void
            }
            "test.expect_fail" => match a0 {
                Value::Fail(e) => (*e).clone(),
                v => {
                    let s = self.show(&v, true)?;
                    return self.panic(format!("expected an error, found {s}"));
                }
            },
            _ => return self.panic(format!("unknown builtin `{name}`")),
        })
    }

    // ---- methods

    /// `recv.name(args)`, dispatched on the runtime value: a user method if its type
    /// has one, otherwise a builtin method.
    pub fn call_method_by_name(&mut self, recv: Value, name: &str, args: Vec<Value>) -> R<Value> {
        if let Value::Adt(a) = &recv {
            let ty = a.borrow().ty;
            if let Some(m) = self.user_method(ty, name) {
                return self.call_user(m, Some(slot(recv)), args.into_iter().map(slot).collect());
            }
        }
        self.builtin_method(recv, name, args, None)
    }

    /// A method of a builtin type, or an automatic method of a user type. `ret` is the
    /// static result type, which gives an empty `sum` its zero.
    pub fn builtin_method(
        &mut self,
        recv: Value,
        name: &str,
        args: Vec<Value>,
        ret: Option<TyId>,
    ) -> R<Value> {
        match name {
            "clone" => return self.copy(&recv),
            "to_str" if !matches!(recv, Value::Bytes(_)) => {
                return Ok(Value::str(&self.display(&recv)?))
            }
            "eq" => return Ok(Value::Bool(self.values_eq(&recv, &arg(&args, 0))?)),
            "compare" => return Ok(Value::int(self.compare(&recv, &arg(&args, 0))?)),
            "hash" => {
                self.feed(&recv, &arg(&args, 0))?;
                return Ok(Value::Void);
            }
            _ => {}
        }
        match recv {
            Value::Int(n, k) => self.int_method(n, k, name, &args),
            Value::Float(x, f32) => self.float_method(x, f32, name, &args),
            Value::Char(c) => Ok(match name {
                "to_int" => Value::int(c as i128),
                "is_digit" => Value::Bool(c.is_ascii_digit()),
                "is_alpha" => Value::Bool(c.is_alphabetic()),
                "is_whitespace" => Value::Bool(c.is_whitespace()),
                "to_upper" => Value::Char(single(c.to_uppercase()).unwrap_or(c)),
                "to_lower" => Value::Char(single(c.to_lowercase()).unwrap_or(c)),
                _ => return self.no_method(name),
            }),
            Value::Str(s) if name == "message" => Ok(Value::Str(s)),
            Value::Str(s) => self.str_method(s, name, &args),
            Value::Bytes(b) => self.bytes_method(b, name, &args),
            Value::Duration(ns) => Ok(match name {
                "to_ns" => Value::int(ns as i128),
                "to_us" => Value::int((ns / 1_000) as i128),
                "to_ms" => Value::int((ns / 1_000_000) as i128),
                "to_s" => Value::int((ns / 1_000_000_000) as i128),
                _ => return self.no_method(name),
            }),
            Value::Size(b) => Ok(match name {
                "to_bytes" => Value::int(b as i128),
                "to_kb" => Value::int((b / 1024) as i128),
                "to_mb" => Value::int((b / (1024 * 1024)) as i128),
                _ => return self.no_method(name),
            }),
            Value::Range(r) => {
                let (lo, hi) = (r.lo.as_int(), r.hi.as_int());
                let last = if r.inclusive { hi } else { hi - 1 };
                let kind = match &r.lo {
                    Value::Char(_) => RKind::Char,
                    Value::Int(_, k) => RKind::Int(*k),
                    _ => RKind::Int(IntK::Int),
                };
                Ok(match name {
                    "contains" => Value::Bool(self.range_contains(&r, &arg(&args, 0))?),
                    "is_empty" => {
                        let c = self.compare(&r.lo, &r.hi)?;
                        Value::Bool(if r.inclusive { c > 0 } else { c >= 0 })
                    }
                    "len" => {
                        let n = (last - lo + 1).max(0);
                        if n > i64::MAX as i128 {
                            return self.panic("integer overflow");
                        }
                        Value::int(n)
                    }
                    "rev" => Value::seq(SeqState::Range {
                        cur: last,
                        last: lo,
                        step: -1,
                        kind,
                    }),
                    "step" => {
                        let n = arg(&args, 0).as_int();
                        if n <= 0 {
                            return self.panic(format!("step must be positive, found {n}"));
                        }
                        Value::seq(SeqState::Range {
                            cur: lo,
                            last,
                            step: n,
                            kind,
                        })
                    }
                    _ => {
                        let v = Value::Range(r);
                        return self.seq_method(v, name, args, ret);
                    }
                })
            }
            Value::List(l) => self.list_method(l, name, args, ret),
            Value::Map(m) => self.map_method(m, name, args, ret),
            Value::Shared(s) if name == "weak" => Ok(Value::Weak(Rc::downgrade(&s))),
            Value::Shared(s) => {
                let v = s.val.borrow().clone();
                self.builtin_method(v, name, args, ret)
            }
            Value::Weak(w) => match (name, w.upgrade()) {
                ("get", Some(s)) => Ok(Value::Shared(s)),
                ("get", None) => Ok(Value::None),
                _ => self.no_method(name),
            },
            Value::Cell(c) => match name {
                // `get` and `set` are short borrows (spec §20.4).
                "get" => {
                    self.cell_begin(&c, false)?;
                    crate::eval::cell_end(&c, false);
                    let v = c.val.borrow().clone();
                    Ok(self.fresh(v))
                }
                "set" => {
                    self.cell_begin(&c, true)?;
                    crate::eval::cell_end(&c, true);
                    let old = c.val.replace(arg(&args, 0));
                    self.end_here(old)?;
                    Ok(Value::Void)
                }
                _ => self.no_method(name),
            },
            Value::Set(m) => {
                let a0 = arg(&args, 0);
                Ok(match name {
                    "len" => Value::int(m.data.borrow().len() as i128),
                    "is_empty" => Value::Bool(m.data.borrow().len() == 0),
                    "contains" => Value::Bool(self.has_key(&m, &a0)?),
                    "add" => {
                        self.check_map_free(&m)?;
                        self.put_key(&m, a0, Value::Void)?;
                        Value::Void
                    }
                    "remove" => {
                        self.check_map_free(&m)?;
                        let at = self.find_key(&m, &a0)?;
                        if let Some(i) = at {
                            let (k, _) = m.data.borrow_mut().take(i);
                            self.end_here(k)?;
                        }
                        Value::Bool(at.is_some())
                    }
                    "clear" => {
                        self.check_map_free(&m)?;
                        let d = std::mem::take(&mut *m.data.borrow_mut());
                        self.end_here(Value::Set(Rc::new(MapObj::new(d))))?;
                        Value::Void
                    }
                    _ => return self.seq_method(Value::Set(m), name, args, ret),
                })
            }
            Value::Seq(_) => self.seq_method(recv, name, args, ret),
            Value::Adt(a) => {
                let (ty, variant) = {
                    let o = a.borrow();
                    (o.ty, o.variant)
                };
                match name {
                    "to_str" => Ok(Value::str(&self.display(&Value::Adt(a))?)),
                    "to_int" => {
                        let v = match self.p.type_info.get(&ty).map(|ti| &ti.shape) {
                            Some(Shape::Choice(vs)) => vs
                                .iter()
                                .find(|vi| Some(vi.def) == variant)
                                .map(|vi| vi.value)
                                .unwrap_or(0),
                            _ => 0,
                        };
                        Ok(Value::int(v))
                    }
                    _ => self.no_method(name),
                }
            }
            _ => self.no_method(name),
        }
    }

    fn no_method<T>(&mut self, name: &str) -> R<T> {
        self.panic(format!("internal: no method `{name}`"))
    }

    pub fn range_contains(&mut self, r: &crate::value::RangeV, v: &Value) -> R<bool> {
        if self.compare(&r.lo, v)? > 0 {
            return Ok(false);
        }
        let c = self.compare(v, &r.hi)?;
        Ok(if r.inclusive { c <= 0 } else { c < 0 })
    }

    fn int_method(&mut self, n: i128, k: IntK, name: &str, args: &[Value]) -> R<Value> {
        let o = arg(args, 0).as_int();
        if let Some(rest) = name.strip_prefix("to_") {
            if let Some(k2) = IntK::from_name(rest) {
                return self.int_result(Some(n), k2);
            }
        }
        Ok(match name {
            "to_f64" => Value::Float(n as f64, false),
            "to_f32" => Value::Float(n as f32 as f64, true),
            "abs" => return self.int_result(n.checked_abs(), k),
            "min" => Value::Int(n.min(o), k),
            "max" => Value::Int(n.max(o), k),
            "wrapping_add" => Value::Int(wrap(n.wrapping_add(o), k), k),
            "wrapping_sub" => Value::Int(wrap(n.wrapping_sub(o), k), k),
            "wrapping_mul" => Value::Int(wrap(n.wrapping_mul(o), k), k),
            "saturating_add" | "saturating_sub" | "saturating_mul" => {
                let r = match name {
                    "saturating_add" => n.checked_add(o),
                    "saturating_sub" => n.checked_sub(o),
                    _ => n.checked_mul(o),
                };
                let r = match r {
                    Some(r) => r.clamp(k.min(), k.max()),
                    None => {
                        let neg = match name {
                            "saturating_mul" => (n < 0) != (o < 0),
                            "saturating_sub" => o > 0,
                            _ => o < 0,
                        };
                        if neg {
                            k.min()
                        } else {
                            k.max()
                        }
                    }
                };
                Value::Int(r, k)
            }
            "checked_add" | "checked_sub" | "checked_mul" => {
                let r = match name {
                    "checked_add" => n.checked_add(o),
                    "checked_sub" => n.checked_sub(o),
                    _ => n.checked_mul(o),
                };
                match r {
                    Some(r) if k.fits(r) => Value::Int(r, k),
                    _ => Value::None,
                }
            }
            "pow" => {
                if o < 0 {
                    return self.panic(format!("negative exponent: {o}"));
                }
                let mut acc: i128 = 1;
                for _ in 0..o {
                    match acc.checked_mul(n) {
                        Some(x) if k.fits(x) => acc = x,
                        _ => return self.panic("integer overflow"),
                    }
                    if acc == 0 || acc == 1 {
                        break;
                    }
                }
                if acc == 1 && n == -1 && o % 2 == 1 {
                    acc = -1;
                }
                Value::Int(acc, k)
            }
            "to_char" => match u32::try_from(n).ok().and_then(char::from_u32) {
                Some(c) => Value::Char(c),
                None => Value::None,
            },
            _ => return self.no_method(name),
        })
    }

    fn float_method(&mut self, x: f64, f32: bool, name: &str, args: &[Value]) -> R<Value> {
        let round = |v: f64| if f32 { v as f32 as f64 } else { v };
        let o = match arg(args, 0) {
            Value::Float(f, _) => f,
            _ => 0.0,
        };
        Ok(match name {
            "to_int" => {
                if x.is_nan() {
                    return self.panic("cannot convert nan to int");
                }
                let t = x.trunc();
                if t < i64::MIN as f64 || t >= i64::MAX as f64 {
                    return self.panic("integer overflow");
                }
                Value::int(t as i128)
            }
            "to_f32" => Value::Float(x as f32 as f64, true),
            "to_f64" => Value::Float(x, false),
            "abs" => Value::Float(x.abs(), f32),
            "sqrt" => Value::Float(round(x.sqrt()), f32),
            "floor" => Value::Float(x.floor(), f32),
            "ceil" => Value::Float(x.ceil(), f32),
            "round" => Value::Float(x.round(), f32),
            "min" => Value::Float(x.min(o), f32),
            "max" => Value::Float(x.max(o), f32),
            "is_nan" => Value::Bool(x.is_nan()),
            _ => return self.no_method(name),
        })
    }

    /// A record of type `d` with its fields in order.
    pub fn adt(&self, d: zex_check::types::DefId, fields: Vec<Value>) -> Value {
        Value::Adt(Rc::new(std::cell::RefCell::new(crate::value::AdtObj {
            ty: d,
            variant: None,
            fields,
            of: None,
        })))
    }

    /// A `Slice` or `SliceMut` over `items[a..b]` (spec §19).
    pub fn make_view(
        &mut self,
        d: zex_check::types::DefId,
        items: Value,
        a: i128,
        b: i128,
    ) -> R<Value> {
        let len = match &items {
            Value::List(l) => l.items.borrow().len(),
            _ => 0,
        };
        // Same text as in a native program (view.rs in zex_zir), where the end is an `int`.
        let b = b.min(i128::from(i64::MAX));
        self.slice_bounds(a, b, len)?;
        Ok(self.adt(d, vec![items, Value::int(a), Value::int(b)]))
    }

    fn slice_bounds(&mut self, a: i128, b: i128, len: usize) -> R<(usize, usize)> {
        if a < 0 || b < a || b > len as i128 {
            return self.panic(format!(
                "slice out of range: start {a}, end {b}, length {len}"
            ));
        }
        Ok((a as usize, b as usize))
    }

    fn str_method(&mut self, s: Rc<str>, name: &str, args: &[Value]) -> R<Value> {
        let a0 = arg(args, 0);
        let sa = a0.as_str();
        Ok(match name {
            "cursor" => {
                let chars = Value::list(s.chars().map(Value::Char).collect());
                let d = self.p.wk.str_cursor;
                self.adt(d, vec![Value::Str(s), chars, Value::int(0), Value::int(0)])
            }
            "len" => Value::int(s.len() as i128),
            "char_count" => Value::int(s.chars().count() as i128),
            "is_empty" => Value::Bool(s.is_empty()),
            "chars" => Value::seq(SeqState::items(s.chars().map(Value::Char).collect())),
            "lines" => Value::seq(SeqState::items(s.lines().map(Value::str).collect())),
            "contains" => Value::Bool(s.contains(&*sa)),
            "starts_with" => Value::Bool(s.starts_with(&*sa)),
            "ends_with" => Value::Bool(s.ends_with(&*sa)),
            "find" => match s.find(&*sa) {
                Some(i) => Value::int(i as i128),
                None => Value::None,
            },
            "split" => {
                if sa.is_empty() {
                    return self.panic("split: the separator is empty");
                }
                Value::seq(SeqState::items(s.split(&*sa).map(Value::str).collect()))
            }
            "trim" => Value::str(s.trim()),
            "to_upper" => Value::str(&s.to_uppercase()),
            "to_lower" => Value::str(&s.to_lowercase()),
            "replace" => Value::str(&s.replace(&*sa, &arg(args, 1).as_str())),
            "repeat" => {
                let n = a0.as_int();
                if n < 0 {
                    return self.panic(format!("repeat count is negative: {n}"));
                }
                if (s.len() as i128).saturating_mul(n) > (1 << 32) {
                    return self.panic("string too long");
                }
                self.want_memory((s.len() as i128).saturating_mul(n), 1)?;
                Value::str(&s.repeat(n as usize))
            }
            "slice" => {
                let (a, b) = self.slice_bounds(a0.as_int(), arg(args, 1).as_int(), s.len())?;
                match s.get(a..b) {
                    Some(t) => Value::str(t),
                    None => {
                        let bad = if s.is_char_boundary(a) { b } else { a };
                        return self
                            .panic(format!("slice is not on a character boundary: index {bad}"));
                    }
                }
            }
            "to_int" => match s.parse::<i64>() {
                Ok(n) => Value::int(n as i128),
                Err(_) => self.fail_simple(&format!(
                    "invalid integer: {}",
                    crate::value::quote_str(&s, '"')
                )),
            },
            "to_f64" => match s.parse::<f64>() {
                Ok(n)
                    if !s.starts_with('+')
                        && !s.chars().any(|c| c.is_alphabetic() && c != 'e' && c != 'E') =>
                {
                    Value::Float(n, false)
                }
                _ => self.fail_simple(&format!(
                    "invalid number: {}",
                    crate::value::quote_str(&s, '"')
                )),
            },
            "to_bytes" => Value::Bytes(Rc::from(s.as_bytes())),
            "message" => Value::Str(s),
            _ => return self.no_method(name),
        })
    }

    fn bytes_method(&mut self, b: Rc<[u8]>, name: &str, args: &[Value]) -> R<Value> {
        let a0 = arg(args, 0);
        Ok(match name {
            "len" => Value::int(b.len() as i128),
            "is_empty" => Value::Bool(b.is_empty()),
            "get" => {
                let i = a0.as_int();
                match usize::try_from(i).ok().and_then(|i| b.get(i)) {
                    Some(&x) => Value::Int(x as i128, IntK::U8),
                    None => Value::None,
                }
            }
            "slice" => {
                let (x, y) = self.slice_bounds(a0.as_int(), arg(args, 1).as_int(), b.len())?;
                Value::Bytes(Rc::from(&b[x..y]))
            }
            "to_str" => match std::str::from_utf8(&b) {
                Ok(s) => Value::str(s),
                Err(_) => self.fail_simple("bytes are not valid UTF-8"),
            },
            // A view of a list with these bytes that nobody else holds.
            "view" => {
                let items = b.iter().map(|&x| Value::Int(i128::from(x), IntK::U8));
                let l = Value::list(items.collect());
                self.make_view(self.p.wk.slice, l, 0, b.len() as i128)?
            }
            _ => return self.no_method(name),
        })
    }

    /// Stable merge sort with a comparison that can fail.
    fn sort_values(&mut self, v: Vec<Value>, f: Option<&Value>) -> R<Vec<Value>> {
        if v.len() <= 1 {
            return Ok(v);
        }
        let mut v = v;
        let right = v.split_off(v.len() / 2);
        let a = self.sort_values(v, f)?;
        let b = self.sort_values(right, f)?;
        let mut out = Vec::with_capacity(a.len() + b.len());
        let (mut i, mut j) = (0, 0);
        while i < a.len() && j < b.len() {
            let c = match f {
                Some(f) => self
                    .call_value(f, vec![b[j].clone(), a[i].clone()])?
                    .as_int(),
                None => self.compare(&b[j], &a[i])?,
            };
            if c < 0 {
                out.push(b[j].clone());
                j += 1;
            } else {
                out.push(a[i].clone());
                i += 1;
            }
        }
        out.extend_from_slice(&a[i..]);
        out.extend_from_slice(&b[j..]);
        Ok(out)
    }

    fn list_method(
        &mut self,
        l: Rc<crate::value::ListObj>,
        name: &str,
        args: Vec<Value>,
        ret: Option<TyId>,
    ) -> R<Value> {
        let a0 = arg(&args, 0);
        let len = l.items.borrow().len();
        Ok(match name {
            "len" => Value::int(len as i128),
            "is_empty" => Value::Bool(len == 0),
            // `Vec` manages the capacity of a list here.
            "reserve" => Value::Void,
            // Builtin views (spec §19).
            "view" => self.make_view(self.p.wk.slice, Value::List(l), 0, len as i128)?,
            "cursor" => self.adt(self.p.wk.cursor, vec![Value::List(l), Value::int(-1)]),
            "push" => {
                self.check_list_free(&l)?;
                l.items.borrow_mut().push(a0);
                Value::Void
            }
            "pop" => {
                self.check_list_free(&l)?;
                l.items.borrow_mut().pop().unwrap_or(Value::None)
            }
            "get" => {
                let i = a0.as_int();
                let v = usize::try_from(i)
                    .ok()
                    .and_then(|i| l.items.borrow().get(i).cloned());
                self.copy(&v.unwrap_or(Value::None))?
            }
            "first" => {
                let v = l.items.borrow().first().cloned();
                self.copy(&v.unwrap_or(Value::None))?
            }
            "last" => {
                let v = l.items.borrow().last().cloned();
                self.copy(&v.unwrap_or(Value::None))?
            }
            "insert" => {
                self.check_list_free(&l)?;
                let i = a0.as_int();
                if i < 0 || i > len as i128 {
                    return self.index_panic(i, len);
                }
                l.items.borrow_mut().insert(i as usize, arg(&args, 1));
                Value::Void
            }
            "remove" => {
                self.check_list_free(&l)?;
                let i = a0.as_int();
                if i < 0 || i >= len as i128 {
                    return self.index_panic(i, len);
                }
                l.items.borrow_mut().remove(i as usize)
            }
            "clear" => {
                self.check_list_free(&l)?;
                // Destroy the old elements in order, like those of a list.
                let old = std::mem::take(&mut *l.items.borrow_mut());
                self.end_here(Value::list(old))?;
                Value::Void
            }
            "swap" => {
                self.check_list_free(&l)?;
                let (i, j) = (a0.as_int(), arg(&args, 1).as_int());
                for k in [i, j] {
                    if k < 0 || k >= len as i128 {
                        return self.index_panic(k, len);
                    }
                }
                l.items.borrow_mut().swap(i as usize, j as usize);
                Value::Void
            }
            "reverse" => {
                self.check_list_free(&l)?;
                l.items.borrow_mut().reverse();
                Value::Void
            }
            "sort" | "sort_by" => {
                self.check_list_free(&l)?;
                let items = l.items.borrow().clone();
                let sorted = {
                    let _lock = Lock::list(&l);
                    let f = if name == "sort_by" { Some(&a0) } else { None };
                    self.sort_values(items, f)?
                };
                *l.items.borrow_mut() = sorted;
                Value::Void
            }
            "contains" => {
                let items = l.items.borrow().clone();
                for x in &items {
                    if self.values_eq(x, &a0)? {
                        return Ok(Value::Bool(true));
                    }
                }
                Value::Bool(false)
            }
            "slice" => {
                let (a, b) = self.slice_bounds(a0.as_int(), arg(&args, 1).as_int(), len)?;
                let items: Vec<Value> = l.items.borrow()[a..b].to_vec();
                Value::list(self.copy_all(&items, false)?)
            }
            "map" | "filter" => {
                let mut s = SeqState::of_list(&l);
                let mut out = Vec::new();
                while let Some(x) = self.seq_next(&mut s)? {
                    if name == "map" {
                        out.push(self.call_value(&a0, vec![x])?);
                    } else if self.call_value(&a0, vec![x.clone()])?.as_bool() {
                        match self.copy(&x) {
                            Ok(x) => out.push(x),
                            Err(f) => return self.lose(out, false, f),
                        }
                    }
                }
                Value::list(out)
            }
            "fold" => {
                let f = arg(&args, 1);
                let mut s = SeqState::of_list(&l);
                let mut acc = a0;
                while let Some(x) = self.seq_next(&mut s)? {
                    acc = self.call_value(&f, vec![acc, x])?;
                }
                acc
            }
            "join" => {
                let items = l.items.borrow();
                let parts: Vec<&str> = items
                    .iter()
                    .map(|v| match v {
                        Value::Str(s) => &**s,
                        _ => "",
                    })
                    .collect();
                Value::str(&parts.join(&a0.as_str()))
            }
            _ => return self.seq_method(Value::List(l), name, args, ret),
        })
    }

    fn map_method(
        &mut self,
        m: Rc<MapObj>,
        name: &str,
        args: Vec<Value>,
        ret: Option<TyId>,
    ) -> R<Value> {
        let a0 = arg(&args, 0);
        Ok(match name {
            "len" => Value::int(m.data.borrow().len() as i128),
            "is_empty" => Value::Bool(m.data.borrow().len() == 0),
            "get" => {
                let v = match self.find_key(&m, &a0)? {
                    Some(i) => m.data.borrow().vals.get(i).cloned(),
                    None => None,
                };
                self.copy(&v.unwrap_or(Value::None))?
            }
            "contains" => Value::Bool(self.has_key(&m, &a0)?),
            "remove" => {
                self.check_map_free(&m)?;
                match self.find_key(&m, &a0)? {
                    Some(i) => {
                        let (k, v) = m.data.borrow_mut().take(i);
                        self.end_here(k)?;
                        v
                    }
                    None => Value::None,
                }
            }
            "keys" => Value::seq(SeqState::of_map(&m, Part::Keys)),
            "values" => Value::seq(SeqState::of_map(&m, Part::Values)),
            "clear" => {
                self.check_map_free(&m)?;
                let d = std::mem::take(&mut *m.data.borrow_mut());
                self.end_here(Value::Map(Rc::new(MapObj::new(d))))?;
                Value::Void
            }
            _ => return self.seq_method(Value::Map(m), name, args, ret),
        })
    }

    /// Stores `v` under key `k` of a map (`m[k] = v`).
    pub fn map_insert(&mut self, m: &MapObj, k: Value, v: Value) -> R<()> {
        self.check_map_free(m)?;
        let id = self.key_id(&k)?;
        let at = self.find_id(m, &id, &k)?;
        // A new entry keeps the key, or a copy if it's held elsewhere.
        let k = match at {
            Some(_) => k,
            None => self.keep_value(k, 1)?,
        };
        if let Some(old) = self.put_at(m, id, at, k, v) {
            self.end_here(old)?;
        }
        Ok(())
    }

    /// Stores `v` at index `i` of a list (`xs[i] = v`).
    pub fn list_set(&mut self, l: &crate::value::ListObj, i: i128, v: Value) -> R<()> {
        self.check_list_free(l)?;
        let len = l.items.borrow().len();
        if i < 0 || i >= len as i128 {
            return self.index_panic(i, len);
        }
        let old = std::mem::replace(&mut l.items.borrow_mut()[i as usize], v);
        self.end_here(old)
    }

    /// A new, empty map.
    pub fn new_map(&self) -> Value {
        Value::Map(Rc::new(MapObj::new(MapData::default())))
    }

    pub fn new_set(&self) -> Value {
        Value::Set(Rc::new(MapObj::new(MapData::default())))
    }

    /// A unit variant.
    pub fn unit_variant(&self, v: zex_check::types::DefId) -> Value {
        let owner = match self.p.def(v).kind {
            DefKind::Variant { owner, .. } => owner,
            _ => v,
        };
        Value::Adt(Rc::new(std::cell::RefCell::new(AdtObj {
            ty: owner,
            variant: Some(v),
            fields: Vec::new(),
            of: None,
        })))
    }
}

fn single(mut it: impl Iterator<Item = char>) -> Option<char> {
    let c = it.next()?;
    if it.next().is_some() {
        None
    } else {
        Some(c)
    }
}

fn io_msg(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => "no such file".into(),
        std::io::ErrorKind::PermissionDenied => "permission denied".into(),
        _ => {
            let s = e.to_string();
            match s.find(" (os error") {
                Some(i) => s[..i].to_lowercase(),
                None => s.to_lowercase(),
            }
        }
    }
}

/// Decodes `b` like `alloc.str.lossy`: every invalid piece becomes U+FFFD. A piece
/// is one byte plus all the continuation bytes that follow it.
fn lossy(mut b: &[u8]) -> String {
    let mut out = String::new();
    loop {
        let n = match std::str::from_utf8(b) {
            Ok(s) => return out + s,
            Err(e) => e.valid_up_to(),
        };
        out.push_str(std::str::from_utf8(&b[..n]).unwrap_or_default());
        out.push('\u{FFFD}');
        b = &b[n + 1..];
        let k = b.iter().take_while(|&&x| x & 0xC0 == 0x80).count();
        b = &b[k..];
    }
}
