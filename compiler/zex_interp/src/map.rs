//! Key lookup (spec §14, §37.4). Uses the program's own `hash` and `eq`, like a
//! native program does.

use std::hash::{BuildHasher, RandomState};
use std::rc::Rc;

use zex_check::program::Shape;
use zex_check::types::IntK;

use crate::libfns::LibFn;
use crate::value::{key_of, slot, Key, MapObj, Value};
use crate::{Interp, R};

fn mix(a: u64, b: u64) -> u64 {
    let x = u128::from(a ^ 0x9E37_79B9_7F4A_7C15) * u128::from(b ^ 0xE703_7ED1_A0B4_28DB);
    (x as u64) ^ ((x >> 64) as u64).rotate_left(23) ^ a.rotate_left(31)
}

impl<'p> Interp<'p> {
    /// A method of `std.hash.Hasher`. The state is in the field `a`. Which hash
    /// function it is stays unspecified (spec §37.4).
    pub fn hasher_fn(&mut self, f: LibFn, me: &Value, args: &[Value]) -> R<Value> {
        match (f, args.first().cloned()) {
            (LibFn::Add, Some(x)) => hash_word(me, x.as_int() as u64),
            (LibFn::AddBytes, Some(Value::Adt(a))) => {
                let (items, lo, hi) = {
                    let o = a.borrow();
                    let at = |i: usize| o.fields.get(i).map_or(0, Value::as_int) as usize;
                    (o.fields.first().cloned(), at(1), at(2))
                };
                if let Some(Value::List(l)) = items {
                    let l = l.items.borrow();
                    let b = l.get(lo..hi).unwrap_or_default();
                    hash_bytes(me, b.iter().map(|x| x.as_int() as u8));
                }
            }
            (LibFn::Finish, _) => {
                let h = mix(state(me), 0xA076_1D64_78BD_642F);
                return Ok(Value::Int(i128::from(h), IntK::U64));
            }
            _ => {}
        }
        Ok(Value::Void)
    }

    /// Part `i` of the hash key chosen for this run of the program.
    pub fn hash_key(&mut self, i: i128) -> Value {
        let s = self.hash_seed.get_or_insert_with(RandomState::new);
        Value::Int(i128::from(s.hash_one(i as u64)), IntK::U64)
    }

    /// Feeds the contents of `v` to the `Hasher` `h`.
    pub fn feed(&mut self, v: &Value, h: &Value) -> R<()> {
        match v {
            Value::Void => {}
            Value::None => hash_word(h, 0x6E6F_6E65),
            Value::Bool(b) => hash_word(h, u64::from(*b)),
            Value::Int(n, _) => hash_word(h, *n as u64),
            Value::Float(f, _) => hash_word(h, f.to_bits()),
            Value::Char(c) => hash_word(h, u64::from(*c)),
            Value::Duration(n) | Value::Size(n) => hash_word(h, *n as u64),
            Value::Str(s) => hash_bytes(h, s.bytes()),
            Value::Bytes(b) => hash_bytes(h, b.iter().copied()),
            Value::Shared(s) => {
                let x = s.val.borrow().clone();
                self.feed(&x, h)?;
            }
            Value::Ref(_) => {
                let x = self.seen(v.clone())?;
                self.feed(&x, h)?;
            }
            Value::Tuple(t) => {
                for x in t.iter() {
                    self.feed(x, h)?;
                }
            }
            Value::List(l) => {
                let items = l.items.borrow().clone();
                hash_word(h, items.len() as u64);
                for x in &items {
                    self.feed(x, h)?;
                }
            }
            Value::Range(r) => {
                self.feed(&r.lo, h)?;
                self.feed(&r.hi, h)?;
            }
            Value::Adt(a) => {
                let (ty, variant, fields) = {
                    let o = a.borrow();
                    (o.ty, o.variant, o.fields.clone())
                };
                if let Some(m) = self.user_method(ty, "hash") {
                    self.call_user(m, Some(slot(v.clone())), vec![slot(h.clone())])?;
                    return Ok(());
                }
                if let Some(Shape::Choice(vs)) = self.p.type_info.get(&ty).map(|t| &t.shape) {
                    let i = vs.iter().position(|x| Some(x.def) == variant);
                    hash_word(h, i.unwrap_or(0) as u64);
                }
                for x in &fields {
                    self.feed(x, h)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Whether the program itself defines equality for this value
    /// or a part of it.
    fn own_key(&self, v: &Value) -> bool {
        match v {
            Value::Tuple(t) => t.iter().any(|x| self.own_key(x)),
            Value::List(l) => l.items.borrow().iter().any(|x| self.own_key(x)),
            Value::Shared(s) => self.own_key(&s.val.borrow()),
            Value::Adt(a) => {
                let a = a.borrow();
                self.user_method(a.ty, "hash").is_some()
                    || self.user_method(a.ty, "eq").is_some()
                    || a.fields.iter().any(|x| self.own_key(x))
            }
            _ => false,
        }
    }

    /// The id under which the key `v` is looked up.
    pub fn key_id(&mut self, v: &Value) -> R<Key> {
        let Some(d) = self.hasher.filter(|_| self.own_key(v)) else {
            return Ok(key_of(v));
        };
        let seed = self.hash_key(0);
        let none = Value::Int(0, IntK::U64);
        let h = self.adt(
            d,
            vec![
                seed,
                none.clone(),
                none.clone(),
                none.clone(),
                none,
                Value::Bool(false),
            ],
        );
        self.feed(v, &h)?;
        Ok(Key::Own(mix(state(&h), 0xA076_1D64_78BD_642F)))
    }

    /// The entry with the key `v`, whose id is `id`.
    pub fn find_id(&mut self, m: &MapObj, id: &Key, v: &Value) -> R<Option<usize>> {
        let at = m.data.borrow().spots(id);
        if !matches!(id, Key::Own(_)) {
            return Ok(at.first().copied());
        }
        for i in at {
            let k = m.data.borrow().keys.get(i).cloned();
            if let Some(k) = k {
                if self.values_eq(&k, v)? {
                    return Ok(Some(i));
                }
            }
        }
        Ok(None)
    }

    pub fn find_key(&mut self, m: &MapObj, v: &Value) -> R<Option<usize>> {
        let id = self.key_id(v)?;
        self.find_id(m, &id, v)
    }

    pub fn has_key(&mut self, m: &MapObj, v: &Value) -> R<bool> {
        if m.data.borrow().len() == 0 {
            return Ok(false);
        }
        Ok(self.find_key(m, v)?.is_some())
    }

    /// Sets the value for key `k` to `v`, given its `id` and the result `at` of looking
    /// it up. Returns the old value, or the key if it isn't needed.
    pub fn put_at(
        &mut self,
        m: &MapObj,
        id: Key,
        at: Option<usize>,
        k: Value,
        v: Value,
    ) -> Option<Value> {
        let mut d = m.data.borrow_mut();
        match at {
            Some(i) => Some(std::mem::replace(&mut d.vals[i], v)),
            None => {
                d.add(id, k, v);
                None
            }
        }
    }

    /// Adds `v` to a set or an entry to a map. Returns what was there for the key.
    pub fn put_key(&mut self, m: &Rc<MapObj>, k: Value, v: Value) -> R<Option<Value>> {
        let id = self.key_id(&k)?;
        let at = self.find_id(m, &id, &k)?;
        Ok(self.put_at(m, id, at, k, v))
    }
}

fn state(h: &Value) -> u64 {
    match h {
        Value::Adt(a) => a.borrow().fields.first().map_or(0, Value::as_int) as u64,
        _ => 0,
    }
}

fn hash_word(h: &Value, x: u64) {
    if let Value::Adt(a) = h {
        let mut o = a.borrow_mut();
        if let Some(f) = o.fields.first_mut() {
            *f = Value::Int(i128::from(mix(f.as_int() as u64, x)), IntK::U64);
        }
    }
}

fn hash_bytes(h: &Value, b: impl Iterator<Item = u8>) {
    let mut n = 0;
    for x in b {
        hash_word(h, u64::from(x));
        n += 1;
    }
    hash_word(h, n);
}
