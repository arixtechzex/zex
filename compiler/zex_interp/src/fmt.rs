//! Values as text (`Display`, spec §14), format specs (spec §1.4), and the
//! automatic `Eq` and `Ord` of builtin and user types.

use std::cmp::Ordering;

use zex_check::program::Shape;
use zex_syntax::token::{Align, FmtKind, FormatSpec};

use crate::value::{duration_str, float_str, quote_str, size_str, AdtObj, Value};
use crate::{Interp, R};

impl<'p> Interp<'p> {
    /// A value as `print` and `"{x}"` show it.
    pub fn display(&mut self, v: &Value) -> R<String> {
        self.show(v, false)
    }

    /// `nested` is true inside a collection, tuple or record, where strings
    /// and chars are quoted.
    pub fn show(&mut self, v: &Value, nested: bool) -> R<String> {
        Ok(match v {
            Value::Void => "void".into(),
            Value::Bool(b) => b.to_string(),
            Value::Int(n, _) => n.to_string(),
            Value::Float(f, is32) => float_str(*f, *is32),
            Value::Char(c) => {
                if nested {
                    quote_str(&c.to_string(), '\'')
                } else {
                    c.to_string()
                }
            }
            Value::Str(s) => {
                if nested {
                    quote_str(s, '"')
                } else {
                    s.to_string()
                }
            }
            Value::Bytes(b) => format!("{b:?}"),
            Value::Shared(s) => {
                let v = s.val.borrow().clone();
                return self.show(&v, nested);
            }
            // These have no `Display`, and the checker rejects them.
            Value::Weak(_) => "weak".into(),
            Value::Cell(_) => "Cell".into(),
            Value::Duration(d) => duration_str(*d),
            Value::Size(d) => size_str(*d),
            Value::None => "none".into(),
            Value::Fail(e) => {
                let e = (**e).clone();
                self.error_message(&e)?
            }
            Value::Tuple(t) => {
                let mut parts = Vec::with_capacity(t.len());
                for x in t.iter() {
                    parts.push(self.show(x, true)?);
                }
                format!("({})", parts.join(", "))
            }
            Value::List(l) => {
                let items = l.items.borrow().clone();
                let mut parts = Vec::with_capacity(items.len());
                for x in &items {
                    parts.push(self.show(x, true)?);
                }
                format!("[{}]", parts.join(", "))
            }
            Value::Map(m) => {
                let (keys, vals) = {
                    let d = m.data.borrow();
                    (d.keys.clone(), d.vals.clone())
                };
                let mut parts = Vec::with_capacity(keys.len());
                for (k, v) in keys.iter().zip(&vals) {
                    let ks = self.show(k, true)?;
                    let vs = self.show(v, true)?;
                    parts.push(format!("{ks}: {vs}"));
                }
                format!("{{{}}}", parts.join(", "))
            }
            Value::Set(m) => {
                let keys = m.data.borrow().keys.clone();
                let mut parts = Vec::with_capacity(keys.len());
                for k in &keys {
                    parts.push(self.show(k, true)?);
                }
                format!("{{{}}}", parts.join(", "))
            }
            Value::Range(r) => {
                let lo = self.show(&r.lo, true)?;
                let hi = self.show(&r.hi, true)?;
                format!("{lo}{}{hi}", if r.inclusive { "..=" } else { ".." })
            }
            Value::Seq(_) => "<seq>".into(),
            Value::Adt(a) => return self.show_adt(v, a),
            // Same as in native code, where a function value has no name.
            Value::Fn(_) | Value::Builtin(_) | Value::Closure(_) => "<fn>".into(),
            Value::Ref(_) => {
                let x = self.seen(v.clone())?;
                return self.show(&x, nested);
            }
        })
    }

    fn show_adt(&mut self, v: &Value, a: &std::rc::Rc<std::cell::RefCell<AdtObj>>) -> R<String> {
        let (ty, variant, fields) = {
            let o = a.borrow();
            (o.ty, o.variant, o.fields.clone())
        };
        if let Some(m) = self.user_method(ty, "to_str") {
            let r = self.call_user(m, Some(crate::value::slot(v.clone())), Vec::new())?;
            return Ok(r.as_str().to_string());
        }
        let p = self.p;
        let tname = &p.def(ty).name;
        let names: Vec<String> = match (&p.type_info.get(&ty).map(|t| &t.shape), variant) {
            (Some(Shape::Record(fs)), _) => fs.iter().map(|f| f.name.clone()).collect(),
            (Some(Shape::Choice(vs)), Some(vd)) => vs
                .iter()
                .find(|x| x.def == vd)
                .and_then(|x| x.fields.as_ref())
                .map(|fs| fs.iter().map(|f| f.name.clone()).collect())
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let mut parts = Vec::with_capacity(fields.len());
        for (i, f) in fields.iter().enumerate() {
            let s = self.show(f, true)?;
            match names.get(i) {
                Some(n) => parts.push(format!("{n}: {s}")),
                None => parts.push(s),
            }
        }
        Ok(match variant {
            Some(vd) => {
                let vname = &p.def(vd).name;
                let has_fields = matches!(
                    &p.type_info.get(&ty).map(|t| &t.shape),
                    Some(Shape::Choice(vs)) if vs.iter().any(|x| x.def == vd && x.fields.is_some())
                );
                if has_fields {
                    format!("{tname}.{vname}({})", parts.join(", "))
                } else {
                    format!("{tname}.{vname}")
                }
            }
            None => format!("{tname}({})", parts.join(", ")),
        })
    }

    /// `{x:spec}` (spec §1.4).
    pub fn format_spec(&mut self, v: &Value, spec: &FormatSpec) -> R<String> {
        let is_num = matches!(v, Value::Int(..) | Value::Float(..));
        let (sign, body) = match v {
            Value::Int(n, _) => {
                let neg = *n < 0;
                let m = n.unsigned_abs();
                let body = match spec.kind {
                    Some(FmtKind::LowerHex) => format!("{m:x}"),
                    Some(FmtKind::UpperHex) => format!("{m:X}"),
                    Some(FmtKind::Binary) => format!("{m:b}"),
                    Some(FmtKind::Octal) => format!("{m:o}"),
                    Some(FmtKind::Exp) => fmt_exp(m as f64, spec.precision),
                    None => m.to_string(),
                };
                (sign_of(neg, spec.plus), body)
            }
            Value::Float(f, is32) => {
                let neg = f.is_sign_negative() && !f.is_nan() && *f != 0.0;
                let a = f.abs();
                let body = if a.is_nan() || a.is_infinite() {
                    float_str(a, *is32)
                } else {
                    match (spec.kind, spec.precision) {
                        (Some(FmtKind::Exp), None) if *is32 => format!("{:e}", a as f32),
                        (Some(FmtKind::Exp), p) => fmt_exp(a, p),
                        (_, Some(p)) => format!("{a:.p$}"),
                        _ => float_str(a, *is32),
                    }
                };
                (sign_of(neg, spec.plus), body)
            }
            _ => (String::new(), self.display(v)?),
        };
        let len = sign.chars().count() + body.chars().count();
        let width = spec.width.unwrap_or(0);
        if len >= width {
            return Ok(format!("{sign}{body}"));
        }
        let pad = width - len;
        if spec.zero && is_num {
            return Ok(format!("{sign}{}{body}", "0".repeat(pad)));
        }
        let text = format!("{sign}{body}");
        let fill = |n: usize| spec.fill.to_string().repeat(n);
        let align = spec
            .align
            .unwrap_or(if is_num { Align::Right } else { Align::Left });
        Ok(match align {
            Align::Left => format!("{text}{}", fill(pad)),
            Align::Right => format!("{}{text}", fill(pad)),
            Align::Center => {
                let l = pad / 2;
                format!("{}{text}{}", fill(l), fill(pad - l))
            }
        })
    }

    // ---- equality

    pub fn values_eq(&mut self, a: &Value, b: &Value) -> R<bool> {
        if matches!(a, Value::Ref(_)) || matches!(b, Value::Ref(_)) {
            let (a, b) = (self.seen(a.clone())?, self.seen(b.clone())?);
            return self.values_eq(&a, &b);
        }
        if matches!(a, Value::Shared(_)) || matches!(b, Value::Shared(_)) {
            // `==` on `shared T` compares the contents (spec §20.2).
            let (a, b) = (a.clone().unshare(), b.clone().unshare());
            return self.values_eq(&a, &b);
        }
        Ok(match (a, b) {
            (Value::Void, Value::Void) | (Value::None, Value::None) => true,
            (Value::None, _) | (_, Value::None) => false,
            (Value::Bool(x), Value::Bool(y)) => x == y,
            (Value::Int(x, _), Value::Int(y, _)) => x == y,
            (Value::Float(x, _), Value::Float(y, _)) => x == y,
            (Value::Char(x), Value::Char(y)) => x == y,
            (Value::Str(x), Value::Str(y)) => x == y,
            (Value::Bytes(x), Value::Bytes(y)) => x == y,
            (Value::Duration(x), Value::Duration(y)) | (Value::Size(x), Value::Size(y)) => x == y,
            (Value::Fail(x), Value::Fail(y)) => {
                let (x, y) = ((**x).clone(), (**y).clone());
                self.values_eq(&x, &y)?
            }
            (Value::Tuple(x), Value::Tuple(y)) => {
                if x.len() != y.len() {
                    return Ok(false);
                }
                for (p, q) in x.iter().zip(y.iter()) {
                    if !self.values_eq(p, q)? {
                        return Ok(false);
                    }
                }
                true
            }
            (Value::List(x), Value::List(y)) => {
                let (x, y) = (x.items.borrow().clone(), y.items.borrow().clone());
                if x.len() != y.len() {
                    return Ok(false);
                }
                for (p, q) in x.iter().zip(y.iter()) {
                    if !self.values_eq(p, q)? {
                        return Ok(false);
                    }
                }
                true
            }
            (Value::Set(x), Value::Set(y)) => {
                let (ids, keys) = {
                    let d = x.data.borrow();
                    (d.ids.clone(), d.keys.clone())
                };
                if ids.len() != y.data.borrow().len() {
                    return Ok(false);
                }
                for (id, k) in ids.iter().zip(&keys) {
                    if self.find_id(y, id, k)?.is_none() {
                        return Ok(false);
                    }
                }
                true
            }
            (Value::Map(x), Value::Map(y)) => {
                let (ids, keys, vals) = {
                    let d = x.data.borrow();
                    (d.ids.clone(), d.keys.clone(), d.vals.clone())
                };
                if ids.len() != y.data.borrow().len() {
                    return Ok(false);
                }
                for (id, (k, v)) in ids.iter().zip(keys.iter().zip(&vals)) {
                    let w = match self.find_id(y, id, k)? {
                        Some(i) => y.data.borrow().vals.get(i).cloned(),
                        None => None,
                    };
                    match w {
                        Some(w) if self.values_eq(v, &w)? => {}
                        _ => return Ok(false),
                    }
                }
                true
            }
            (Value::Range(x), Value::Range(y)) => {
                x.inclusive == y.inclusive
                    && self.values_eq(&x.lo, &y.lo)?
                    && self.values_eq(&x.hi, &y.hi)?
            }
            (Value::Adt(x), Value::Adt(y)) => {
                let ty = x.borrow().ty;
                if let Some(m) = self.user_method(ty, "eq") {
                    let r = self.call_user(
                        m,
                        Some(crate::value::slot(a.clone())),
                        vec![crate::value::slot(b.clone())],
                    )?;
                    return Ok(r.as_bool());
                }
                let (xo, yo) = (x.borrow(), y.borrow());
                if xo.ty != yo.ty || xo.variant != yo.variant || xo.fields.len() != yo.fields.len()
                {
                    return Ok(false);
                }
                let (xf, yf) = (xo.fields.clone(), yo.fields.clone());
                drop((xo, yo));
                for (p, q) in xf.iter().zip(yf.iter()) {
                    if !self.values_eq(p, q)? {
                        return Ok(false);
                    }
                }
                true
            }
            (Value::Fn(x), Value::Fn(y)) => x == y,
            (Value::Builtin(x), Value::Builtin(y)) => x == y,
            _ => false,
        })
    }

    /// Compares two values of the same type: negative, zero or positive.
    pub fn compare(&mut self, a: &Value, b: &Value) -> R<i128> {
        let ord = |o: Option<Ordering>| match o {
            Some(Ordering::Less) => -1,
            Some(Ordering::Greater) => 1,
            _ => 0,
        };
        Ok(match (a, b) {
            (Value::None, Value::None) => 0,
            (Value::None, _) => -1,
            (_, Value::None) => 1,
            (Value::Bool(x), Value::Bool(y)) => ord(x.partial_cmp(y)),
            (Value::Int(x, _), Value::Int(y, _)) => ord(x.partial_cmp(y)),
            // NaNs come after all numbers and are equal to each other. That makes it a total
            // order on floats, for `sort` and everything built on it. `<` and the other
            // operators don't go through here.
            (Value::Float(x, _), Value::Float(y, _)) => match x.partial_cmp(y) {
                None => ord(x.is_nan().partial_cmp(&y.is_nan())),
                o => ord(o),
            },
            (Value::Char(x), Value::Char(y)) => ord(x.partial_cmp(y)),
            (Value::Str(x), Value::Str(y)) => ord(x.as_bytes().partial_cmp(y.as_bytes())),
            (Value::Bytes(x), Value::Bytes(y)) => ord(x.partial_cmp(y)),
            (Value::Duration(x), Value::Duration(y)) | (Value::Size(x), Value::Size(y)) => {
                ord(x.partial_cmp(y))
            }
            (Value::Tuple(x), Value::Tuple(y)) => {
                let (x, y) = (x.to_vec(), y.to_vec());
                self.compare_seq(&x, &y)?
            }
            (Value::List(x), Value::List(y)) => {
                let (x, y) = (x.items.borrow().clone(), y.items.borrow().clone());
                self.compare_seq(&x, &y)?
            }
            (Value::Adt(x), Value::Adt(y)) => {
                let ty = x.borrow().ty;
                if let Some(m) = self.user_method(ty, "compare") {
                    let r = self.call_user(
                        m,
                        Some(crate::value::slot(a.clone())),
                        vec![crate::value::slot(b.clone())],
                    )?;
                    return Ok(r.as_int().signum());
                }
                let (xv, yv) = (x.borrow().variant, y.borrow().variant);
                if xv != yv {
                    let idx = |v: Option<zex_check::types::DefId>| match (
                        &self.p.type_info.get(&ty).map(|t| &t.shape),
                        v,
                    ) {
                        (Some(Shape::Choice(vs)), Some(d)) => {
                            vs.iter().position(|x| x.def == d).unwrap_or(0)
                        }
                        _ => 0,
                    };
                    return Ok(ord(idx(xv).partial_cmp(&idx(yv))));
                }
                let (xf, yf) = (x.borrow().fields.clone(), y.borrow().fields.clone());
                self.compare_seq(&xf, &yf)?
            }
            _ => 0,
        })
    }

    fn compare_seq(&mut self, x: &[Value], y: &[Value]) -> R<i128> {
        for (p, q) in x.iter().zip(y.iter()) {
            let c = self.compare(p, q)?;
            if c != 0 {
                return Ok(c);
            }
        }
        Ok(match x.len().cmp(&y.len()) {
            Ordering::Less => -1,
            Ordering::Equal => 0,
            Ordering::Greater => 1,
        })
    }
}

fn sign_of(neg: bool, plus: bool) -> String {
    if neg {
        "-".into()
    } else if plus {
        "+".into()
    } else {
        String::new()
    }
}

fn fmt_exp(a: f64, prec: Option<usize>) -> String {
    match prec {
        Some(p) => format!("{a:.p$e}"),
        None => format!("{a:e}"),
    }
}
