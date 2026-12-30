//! Runtime values.
//!
//! Converting `T` to `T?` or `T!` changes nothing: `none` is [`Value::None`] and an
//! error is [`Value::Fail`]. A refined value (`Age`) is just its base value.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Deref;
use std::rc::Rc;

use zex_check::types::{DefId, IntK, TyId};
use zex_syntax::ast::NodeId;

use crate::eval::Place;
use crate::seq::SeqState;

/// Storage behind a name.
pub type Slot = Rc<SlotObj>;

pub struct SlotObj {
    val: RefCell<Value>,
    /// The field or element this slot stands for while it's borrowed with `mut`. A view
    /// created from the name modifies that place (spec §19).
    pub of: Option<Place>,
}

impl Deref for SlotObj {
    type Target = RefCell<Value>;

    fn deref(&self) -> &RefCell<Value> {
        &self.val
    }
}

pub fn slot(v: Value) -> Slot {
    Rc::new(SlotObj {
        val: RefCell::new(v),
        of: None,
    })
}

/// A slot holding the value of the place `of`.
pub fn slot_of(v: Value, of: Place) -> Slot {
    Rc::new(SlotObj {
        val: RefCell::new(v),
        of: Some(of),
    })
}

#[derive(Clone)]
pub enum Value {
    Void,
    Bool(bool),
    Int(i128, IntK),
    /// The flag is set for `f32`.
    Float(f64, bool),
    Char(char),
    Str(Rc<str>),
    Bytes(Rc<[u8]>),
    /// In nanoseconds.
    Duration(i64),
    /// In bytes.
    Size(i64),
    None,
    /// An error value (`fail e`).
    Fail(Rc<Value>),
    Tuple(Rc<[Value]>),
    List(Rc<ListObj>),
    Map(Rc<MapObj>),
    Set(Rc<MapObj>),
    Range(Rc<RangeV>),
    Seq(Rc<RefCell<Option<SeqState>>>),
    Adt(Rc<RefCell<AdtObj>>),
    Fn(DefId),
    Builtin(&'static str),
    Closure(Rc<ClosureObj>),
    /// `shared x` (spec §20.2): copies share the contents, which are read-only.
    Shared(Rc<SharedObj>),
    /// `s.weak()` (spec §20.3).
    Weak(std::rc::Weak<SharedObj>),
    /// `Cell(x)` (spec §20.4): contents modified through a checked borrow.
    Cell(Rc<CellObj>),
    /// In a `mut` field of a view: the place it borrows (spec §19). Never occurs
    /// anywhere else, and reading the field reads that place.
    Ref(Rc<Place>),
}

impl Value {
    pub fn str(s: &str) -> Value {
        Value::Str(Rc::from(s))
    }

    pub fn int(n: i128) -> Value {
        Value::Int(n, IntK::Int)
    }

    pub fn list(items: Vec<Value>) -> Value {
        Value::List(Rc::new(ListObj::new(items)))
    }

    pub fn tuple(items: Vec<Value>) -> Value {
        Value::Tuple(Rc::from(items))
    }

    pub fn seq(s: SeqState) -> Value {
        Value::Seq(Rc::new(RefCell::new(Some(s))))
    }

    pub fn is_none(&self) -> bool {
        matches!(self, Value::None)
    }

    pub fn as_int(&self) -> i128 {
        match self {
            Value::Int(n, _) => *n,
            Value::Char(c) => *c as i128,
            _ => 0,
        }
    }

    pub fn as_bool(&self) -> bool {
        matches!(self, Value::Bool(true))
    }

    pub fn as_str(&self) -> Rc<str> {
        match self {
            Value::Str(s) => s.clone(),
            _ => Rc::from(""),
        }
    }
}

pub struct ListObj {
    pub items: RefCell<Vec<Value>>,
    /// Number of iterations over this list in progress.
    pub iterating: Cell<u32>,
    /// A fixed array (`[T; N]`, spec §24.1). It's copied if its items are.
    pub fixed: bool,
}

impl ListObj {
    pub fn new(items: Vec<Value>) -> ListObj {
        ListObj {
            items: RefCell::new(items),
            iterating: Cell::new(0),
            fixed: false,
        }
    }

    pub fn array(items: Vec<Value>) -> ListObj {
        ListObj {
            items: RefCell::new(items),
            iterating: Cell::new(0),
            fixed: true,
        }
    }
}

/// A map in insertion order. Also used for sets, with `Void` values.
#[derive(Default)]
pub struct MapData {
    pub keys: Vec<Value>,
    pub vals: Vec<Value>,
    /// Lookup id of each key.
    pub ids: Vec<Key>,
    index: HashMap<Key, usize>,
    /// Entries whose key has a user-defined `hash` or `eq`, by hash.
    own: HashMap<u64, Vec<usize>>,
}

impl MapData {
    /// Entries that might have this key, oldest first. For a [`Key::Own`], the
    /// program's `eq` has to decide between them.
    pub fn spots(&self, id: &Key) -> Vec<usize> {
        match id {
            Key::Own(h) => self.own.get(h).cloned().unwrap_or_default(),
            id => self.index.get(id).copied().into_iter().collect(),
        }
    }

    /// Adds an entry for a key that isn't in the map.
    pub fn add(&mut self, id: Key, k: Value, v: Value) {
        let i = self.keys.len();
        match &id {
            Key::Own(h) => self.own.entry(*h).or_default().push(i),
            id => {
                self.index.insert(id.clone(), i);
            }
        }
        self.ids.push(id);
        self.keys.push(k);
        self.vals.push(v);
    }

    /// Removes entry `i`.
    pub fn take(&mut self, i: usize) -> (Value, Value) {
        match self.ids.remove(i) {
            Key::Own(h) => {
                if let Some(at) = self.own.get_mut(&h) {
                    at.retain(|x| *x != i);
                }
            }
            id => {
                self.index.remove(&id);
            }
        }
        for x in self
            .index
            .values_mut()
            .chain(self.own.values_mut().flatten())
        {
            if *x > i {
                *x -= 1;
            }
        }
        (self.keys.remove(i), self.vals.remove(i))
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }
}

pub struct MapObj {
    pub data: RefCell<MapData>,
    pub iterating: Cell<u32>,
}

impl MapObj {
    pub fn new(data: MapData) -> MapObj {
        MapObj {
            data: RefCell::new(data),
            iterating: Cell::new(0),
        }
    }
}

pub struct SharedObj {
    /// Taken out when the last handle is destroyed.
    pub val: RefCell<Value>,
}

/// Contents of a `Cell` and its current borrows (spec §20.4).
pub struct CellObj {
    pub val: Slot,
    /// Number of `read()` borrows in progress.
    pub readers: Cell<u32>,
    /// Whether an `edit()` borrow is in progress.
    pub writing: Cell<bool>,
}

impl Value {
    pub fn shared(v: Value) -> Value {
        Value::Shared(Rc::new(SharedObj {
            val: RefCell::new(v),
        }))
    }

    pub fn cell(v: Value) -> Value {
        Value::Cell(Rc::new(CellObj {
            val: slot(v),
            readers: Cell::new(0),
            writing: Cell::new(false),
        }))
    }

    /// The contents of a `shared` value, through all levels.
    pub fn unshare(self) -> Value {
        match self {
            Value::Shared(s) => s.val.borrow().clone().unshare(),
            v => v,
        }
    }
}

pub struct RangeV {
    pub lo: Value,
    pub hi: Value,
    pub inclusive: bool,
}

pub struct AdtObj {
    /// The record or choice.
    pub ty: DefId,
    /// For a choice, the variant.
    pub variant: Option<DefId>,
    pub fields: Vec<Value>,
    /// The full type including type arguments, if known where the value was created.
    /// `as` uses this to distinguish `Box<int>` from `Box<str>`.
    pub of: Option<TyId>,
}

pub struct ClosureObj {
    /// The closure literal.
    pub expr: NodeId,
    pub captured: HashMap<NodeId, Slot>,
    /// Whether it modifies its captures.
    pub changes: bool,
    /// Whether it's currently running.
    pub busy: std::cell::Cell<bool>,
}

/// A map key or set element in hashable form (spec §15, rule 9).
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Key {
    Void,
    None,
    Bool(bool),
    Int(i128),
    Float(u64),
    Char(char),
    Str(Rc<str>),
    Bytes(Rc<[u8]>),
    Duration(i64),
    Size(i64),
    Tuple(Vec<Key>),
    List(Vec<Key>),
    Adt(DefId, Option<DefId>, Vec<Key>),
    /// Hash computed by the program's own `hash`.
    Own(u64),
    Other,
}

pub fn key_of(v: &Value) -> Key {
    match v {
        Value::Void => Key::Void,
        Value::None => Key::None,
        Value::Bool(b) => Key::Bool(*b),
        Value::Int(n, _) => Key::Int(*n),
        Value::Float(f, _) => Key::Float(f.to_bits()),
        Value::Char(c) => Key::Char(*c),
        Value::Str(s) => Key::Str(s.clone()),
        Value::Bytes(b) => Key::Bytes(b.clone()),
        Value::Duration(d) => Key::Duration(*d),
        Value::Size(d) => Key::Size(*d),
        Value::Tuple(t) => Key::Tuple(t.iter().map(key_of).collect()),
        Value::List(l) => Key::List(l.items.borrow().iter().map(key_of).collect()),
        Value::Shared(s) => key_of(&s.val.borrow()),
        Value::Adt(a) => {
            let a = a.borrow();
            Key::Adt(a.ty, a.variant, a.fields.iter().map(key_of).collect())
        }
        _ => Key::Other,
    }
}

/// Copies a value of a `Copy` type, so that later changes to one don't show in the
/// other. Values that move are shared, as spec §12 allows.
pub fn fresh(v: Value, is_copy: &dyn Fn(DefId) -> bool) -> Value {
    match v {
        Value::Adt(a) => {
            let copy = is_copy(a.borrow().ty);
            if copy {
                let o = a.borrow();
                let fields = o.fields.iter().map(|f| fresh(f.clone(), is_copy)).collect();
                Value::Adt(Rc::new(RefCell::new(AdtObj {
                    ty: o.ty,
                    variant: o.variant,
                    fields,
                    of: o.of,
                })))
            } else {
                Value::Adt(a)
            }
        }
        Value::List(l) if l.fixed && copyable(&l.items.borrow(), is_copy) => {
            let items = l
                .items
                .borrow()
                .iter()
                .map(|x| fresh(x.clone(), is_copy))
                .collect();
            Value::List(Rc::new(ListObj::array(items)))
        }
        // If it contains something that moves, keep the same tuple, since it may be on
        // record as the owner.
        Value::Tuple(t) if copyable(&t, is_copy) => {
            let new = |x: &Value| matches!(x, Value::Adt(_) | Value::Tuple(_) | Value::List(_));
            if t.iter().any(new) {
                Value::tuple(t.iter().map(|x| fresh(x.clone(), is_copy)).collect())
            } else {
                Value::Tuple(t)
            }
        }
        v => v,
    }
}

/// Whether all items of a fixed array are `Copy`.
fn copyable(items: &[Value], is_copy: &dyn Fn(DefId) -> bool) -> bool {
    items.iter().all(|v| match v {
        Value::Adt(a) => is_copy(a.borrow().ty),
        Value::Tuple(t) => copyable(t, is_copy),
        Value::List(l) => l.fixed && copyable(&l.items.borrow(), is_copy),
        Value::Map(_)
        | Value::Set(_)
        | Value::Seq(_)
        | Value::Closure(_)
        | Value::Cell(_)
        | Value::Fail(_) => false,
        _ => true,
    })
}

// ---- text

/// Shortest text that parses back to the same number (spec §14).
pub fn float_str(f: f64, is_f32: bool) -> String {
    if f.is_nan() {
        return "nan".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "inf".into() } else { "-inf".into() };
    }
    // Rust's `{:e}` is the shortest form that round-trips, with the exponent in the
    // notation spec §14 asks for (`1e21`, `1.5e-9`, no `+`, no leading zero).
    let exp_form = if is_f32 {
        format!("{:e}", f as f32)
    } else {
        format!("{f:e}")
    };
    let e: i32 = exp_form
        .rsplit_once('e')
        .and_then(|(_, x)| x.parse().ok())
        .unwrap_or(0);
    if f != 0.0 && !(-7..21).contains(&e) {
        return exp_form;
    }
    if is_f32 {
        format!("{}", f as f32)
    } else {
        format!("{f}")
    }
}

const DURATION_UNITS: [(&str, i64); 7] = [
    ("d", 86_400_000_000_000),
    ("h", 3_600_000_000_000),
    ("m", 60_000_000_000),
    ("s", 1_000_000_000),
    ("ms", 1_000_000),
    ("us", 1_000),
    ("ns", 1),
];

const SIZE_UNITS: [(&str, i64); 5] = [
    ("tb", 1 << 40),
    ("gb", 1 << 30),
    ("mb", 1 << 20),
    ("kb", 1 << 10),
    ("b", 1),
];

fn unit_str(n: i64, units: &[(&str, i64)], zero: &str) -> String {
    if n == 0 {
        return zero.into();
    }
    for (u, k) in units {
        if n % k == 0 {
            return format!("{}{u}", n / k);
        }
    }
    format!("{n}")
}

pub fn duration_str(ns: i64) -> String {
    unit_str(ns, &DURATION_UNITS, "0s")
}

pub fn size_str(b: i64) -> String {
    unit_str(b, &SIZE_UNITS, "0b")
}

/// A string or char literal as shown inside a collection.
pub fn quote_str(s: &str, q: char) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push(q);
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            '\\' => out.push_str("\\\\"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

// Dropping the head of a chain of a million records (`next: Node?`) drops the
// whole chain. With Rust's own drop glue every link would take a call, and
// we'd overflow the stack and abort, where a native program panics or
// succeeds. So we take out whatever a value holds exclusively and drop it in a
// loop, one value at a time.

impl Drop for AdtObj {
    fn drop(&mut self) {
        if !self.fields.is_empty() {
            drop_all(std::mem::take(&mut self.fields));
        }
    }
}

impl Drop for ListObj {
    fn drop(&mut self) {
        let items = self.items.get_mut();
        if !items.is_empty() {
            drop_all(std::mem::take(items));
        }
    }
}

impl Drop for SlotObj {
    fn drop(&mut self) {
        let v = std::mem::replace(self.val.get_mut(), Value::Void);
        if holds(&v) {
            drop_all(vec![v]);
        }
    }
}

impl Drop for SharedObj {
    fn drop(&mut self) {
        let v = std::mem::replace(self.val.get_mut(), Value::Void);
        if holds(&v) {
            drop_all(vec![v]);
        }
    }
}

/// Whether the value can hold others that are dropped with it.
fn holds(v: &Value) -> bool {
    matches!(
        v,
        Value::Adt(_)
            | Value::List(_)
            | Value::Tuple(_)
            | Value::Fail(_)
            | Value::Shared(_)
            | Value::Cell(_)
    )
}

/// Drops the values and everything they hold exclusively, without recursion.
fn drop_all(mut todo: Vec<Value>) {
    while let Some(v) = todo.pop() {
        match v {
            Value::Adt(a) => {
                if let Ok(a) = Rc::try_unwrap(a) {
                    todo.append(&mut a.into_inner().fields);
                }
            }
            Value::List(l) => {
                if let Ok(mut l) = Rc::try_unwrap(l) {
                    todo.append(l.items.get_mut());
                }
            }
            Value::Tuple(mut t) => {
                if let Some(xs) = Rc::get_mut(&mut t) {
                    todo.extend(xs.iter_mut().map(|x| std::mem::replace(x, Value::Void)));
                }
            }
            Value::Fail(e) => {
                if let Ok(e) = Rc::try_unwrap(e) {
                    todo.push(e);
                }
            }
            Value::Shared(s) => {
                if let Ok(mut s) = Rc::try_unwrap(s) {
                    todo.push(std::mem::replace(s.val.get_mut(), Value::Void));
                }
            }
            Value::Cell(c) => {
                if let Ok(c) = Rc::try_unwrap(c) {
                    if let Ok(mut s) = Rc::try_unwrap(c.val) {
                        todo.push(std::mem::replace(s.val.get_mut(), Value::Void));
                    }
                }
            }
            _ => {}
        }
    }
}
