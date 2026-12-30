//! Lazy sequences (`Seq<T>`, spec §5.3, §14), sequence and lending functions (spec
//! §18), and the iteration guard, which makes it a panic to modify a collection
//! while iterating over it.
//!
//! A sequence is driven by pushing its elements into a sink. That way the
//! body of a sequence function stays on the Rust stack between its
//! `yield`s. At a `yield` we set the function's frames aside, run the
//! consumer, and put them back.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use zex_check::types::{DefId, IntK, Ty, TyId};

use crate::value::{slot, ListObj, MapData, MapObj, Slot, Value};
use crate::{Flow, Interp, R};

/// Receives the elements of a sequence. `Ok(false)` stops it.
pub type Sink<'p> = Box<dyn FnMut(&mut Interp<'p>, &Slot) -> R<bool> + 'p>;

pub(crate) fn sink<'p>(f: impl FnMut(&mut Interp<'p>, &Slot) -> R<bool> + 'p) -> Sink<'p> {
    Box::new(f)
}

/// A running sequence or lending function.
pub struct GenCx<'p> {
    pub target: u64,
    /// Index of its first frame.
    pub base: usize,
    pub sink: Option<Sink<'p>>,
    /// Whether it gives its items away (`Seq<own T>`).
    pub own: bool,
}

/// Marks a collection as being iterated over for as long as this lives.
pub enum Lock {
    List(Rc<ListObj>),
    Map(Rc<MapObj>),
}

impl Lock {
    pub fn list(l: &Rc<ListObj>) -> Lock {
        l.iterating.set(l.iterating.get() + 1);
        Lock::List(l.clone())
    }

    pub fn map(m: &Rc<MapObj>) -> Lock {
        m.iterating.set(m.iterating.get() + 1);
        Lock::Map(m.clone())
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        match self {
            Lock::List(l) => l.iterating.set(l.iterating.get().saturating_sub(1)),
            Lock::Map(m) => m.iterating.set(m.iterating.get().saturating_sub(1)),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Keys,
    Values,
    Pairs,
}

/// What a range iterates over.
#[derive(Clone, Copy)]
pub enum RKind {
    Int(IntK),
    Char,
}

pub enum SeqState {
    /// Integers (or chars) from `cur` to `last` inclusive, by `step`.
    Range {
        cur: i128,
        last: i128,
        step: i128,
        kind: RKind,
    },
    List {
        list: Rc<ListObj>,
        i: usize,
        _lock: Lock,
    },
    MapIter {
        map: Rc<MapObj>,
        i: usize,
        part: Part,
        _lock: Lock,
    },
    Items {
        items: Vec<Value>,
        i: usize,
    },
    Map(Box<SeqState>, Value),
    Filter(Box<SeqState>, Value),
    TakeWhile(Box<SeqState>, Value, bool),
    SkipWhile(Box<SeqState>, Value, bool),
    Take(Box<SeqState>, i128),
    Skip(Box<SeqState>, i128),
    Enumerate(Box<SeqState>, i128),
    FlatMap {
        inner: Box<SeqState>,
        f: Value,
        buf: Vec<Value>,
        i: usize,
    },
    Chunks(Box<SeqState>, usize),
    /// A call to a sequence function that hasn't started yet (spec §18.2).
    Gen {
        f: DefId,
        me: Option<Slot>,
        args: Vec<Slot>,
    },
}

impl SeqState {
    pub fn items(items: Vec<Value>) -> SeqState {
        SeqState::Items { items, i: 0 }
    }

    pub fn of_list(l: &Rc<ListObj>) -> SeqState {
        SeqState::List {
            list: l.clone(),
            i: 0,
            _lock: Lock::list(l),
        }
    }

    pub fn of_map(m: &Rc<MapObj>, part: Part) -> SeqState {
        SeqState::MapIter {
            map: m.clone(),
            i: 0,
            part,
            _lock: Lock::map(m),
        }
    }
}

/// The value at position `n`. For a range of characters, `None` if that code point
/// isn't a character (the surrogates).
fn range_val(n: i128, kind: RKind) -> Option<Value> {
    match kind {
        RKind::Int(k) => Some(Value::Int(n, k)),
        RKind::Char => char::from_u32(n as u32).map(Value::Char),
    }
}

impl<'p> Interp<'p> {
    /// The sequence for a range (`lo..hi`, `lo..=hi`).
    pub fn range_seq(&self, lo: &Value, hi: &Value, inclusive: bool) -> SeqState {
        let kind = match lo {
            Value::Char(_) => RKind::Char,
            Value::Int(_, k) => RKind::Int(*k),
            _ => RKind::Int(IntK::Int),
        };
        let (a, b) = (lo.as_int(), hi.as_int());
        SeqState::Range {
            cur: a,
            last: if inclusive { b } else { b - 1 },
            step: 1,
            kind,
        }
    }

    /// Takes the state out of a `Seq`. The checker makes sure that every `Seq` is used
    /// only once (spec §18.2), so finding it gone is an internal error. The panic says
    /// where the first walk was.
    pub fn take_seq(&mut self, s: &Rc<RefCell<Option<SeqState>>>) -> R<SeqState> {
        let key = Rc::as_ptr(s) as usize;
        match s.borrow_mut().take() {
            Some(st) => {
                self.seq_used_at.insert(key, self.span);
                Ok(st)
            }
            None => {
                let first = match self.seq_used_at.get(&key) {
                    Some(sp) => format!(" (first walked at {})", self.p.location(*sp)),
                    None => String::new(),
                };
                self.panic(format!("sequence already used{first}"))
            }
        }
    }

    /// Turns something iterable into a sequence, for `loop` and `Seq` methods.
    pub fn make_seq(&mut self, v: Value) -> R<SeqState> {
        Ok(match v {
            Value::Range(r) => self.range_seq(&r.lo, &r.hi, r.inclusive),
            Value::List(l) => SeqState::of_list(&l),
            Value::Set(m) => SeqState::of_map(&m, Part::Keys),
            Value::Map(m) => SeqState::of_map(&m, Part::Pairs),
            Value::Seq(s) => self.take_seq(&s)?,
            Value::Str(s) => SeqState::items(s.chars().map(Value::Char).collect()),
            _ => SeqState::items(Vec::new()),
        })
    }

    pub fn seq_next(&mut self, s: &mut SeqState) -> R<Option<Value>> {
        match s {
            SeqState::Range {
                cur,
                last,
                step,
                kind,
            } => loop {
                if (*step > 0 && *cur > *last) || (*step < 0 && *cur < *last) {
                    return Ok(None);
                }
                let v = range_val(*cur, *kind);
                *cur += *step;
                if v.is_some() {
                    return Ok(v);
                }
            },
            SeqState::List { list, i, .. } => {
                let items = list.items.borrow();
                let v = items.get(*i).cloned();
                *i += 1;
                Ok(v.map(|v| self.fresh(v)))
            }
            SeqState::MapIter { map, i, part, .. } => {
                let d = map.data.borrow();
                if *i >= d.len() {
                    return Ok(None);
                }
                let (k, v) = (d.keys[*i].clone(), d.vals[*i].clone());
                *i += 1;
                Ok(Some(match part {
                    Part::Keys => k,
                    Part::Values => v,
                    Part::Pairs => Value::tuple(vec![k, v]),
                }))
            }
            // The sequence owns the items and hands over each one.
            SeqState::Items { items, i } => {
                let v = items.get_mut(*i).map(|x| std::mem::replace(x, Value::Void));
                *i += 1;
                Ok(v)
            }
            _ => self.internal_seq(),
        }
    }

    fn internal_seq<T>(&mut self) -> R<T> {
        self.panic("internal error: a sequence adaptor driven by pulling")
    }

    /// Pushes every element of `s` into `k` until that says stop.
    pub fn drive(&mut self, s: SeqState, mut k: Sink<'p>) -> R<()> {
        match s {
            SeqState::Gen { f, me, args } => self.drive_gen(f, me, args, k).map(|_| ()),
            SeqState::Map(inner, f) => self.drive(
                *inner,
                sink(move |me, x| {
                    let v = x.borrow().clone();
                    let y = me.call_value(&f, vec![v])?;
                    me.lend_made(y, &mut k)
                }),
            ),
            SeqState::Filter(inner, f) => self.drive(
                *inner,
                sink(move |me, x| {
                    let v = x.borrow().clone();
                    if me.call_value(&f, vec![v])?.as_bool() {
                        k(me, x)
                    } else {
                        Ok(true)
                    }
                }),
            ),
            SeqState::TakeWhile(inner, f, done) => {
                if done {
                    return Ok(());
                }
                self.drive(
                    *inner,
                    sink(move |me, x| {
                        let v = x.borrow().clone();
                        if me.call_value(&f, vec![v])?.as_bool() {
                            k(me, x)
                        } else {
                            Ok(false)
                        }
                    }),
                )
            }
            SeqState::SkipWhile(inner, f, mut skipping) => self.drive(
                *inner,
                sink(move |me, x| {
                    if skipping {
                        let v = x.borrow().clone();
                        if me.call_value(&f, vec![v])?.as_bool() {
                            return Ok(true);
                        }
                        skipping = false;
                    }
                    k(me, x)
                }),
            ),
            SeqState::Take(inner, n) => {
                if n <= 0 {
                    return Ok(());
                }
                let mut left = n;
                self.drive(
                    *inner,
                    sink(move |me, x| {
                        left -= 1;
                        let go = k(me, x)?;
                        Ok(go && left > 0)
                    }),
                )
            }
            SeqState::Skip(inner, mut left) => self.drive(
                *inner,
                sink(move |me, x| {
                    if left > 0 {
                        left -= 1;
                        return Ok(true);
                    }
                    k(me, x)
                }),
            ),
            SeqState::Enumerate(inner, mut i) => self.drive(
                *inner,
                sink(move |me, x| {
                    let v = Value::tuple(vec![Value::int(i), x.borrow().clone()]);
                    i += 1;
                    k(me, &slot(v))
                }),
            ),
            SeqState::FlatMap { inner, f, buf, i } => {
                for x in buf.into_iter().skip(i) {
                    if !k(self, &slot(x))? {
                        return Ok(());
                    }
                }
                self.drive(
                    *inner,
                    sink(move |me, x| {
                        let v = x.borrow().clone();
                        let items = match me.call_value(&f, vec![v])? {
                            Value::List(l) => l.items.borrow().clone(),
                            Value::Seq(s) => {
                                let st = me.take_seq(&s)?;
                                me.seq_collect(st)?
                            }
                            _ => Vec::new(),
                        };
                        for y in items {
                            if !me.lend_made(y, &mut k)? {
                                return Ok(false);
                            }
                        }
                        Ok(true)
                    }),
                )
            }
            SeqState::Chunks(inner, n) => {
                let buf: Rc<RefCell<Vec<Value>>> = Rc::default();
                let stopped = Rc::new(Cell::new(false));
                let k = Rc::new(RefCell::new(k));
                let (b2, s2, k2) = (buf.clone(), stopped.clone(), k.clone());
                self.drive(
                    *inner,
                    sink(move |me, x| {
                        let x = me.keep_item(x)?;
                        b2.borrow_mut().push(x);
                        if b2.borrow().len() < n {
                            return Ok(true);
                        }
                        let chunk = std::mem::take(&mut *b2.borrow_mut());
                        let go = (k2.borrow_mut())(me, &slot(Value::list(chunk)))?;
                        s2.set(!go);
                        Ok(go)
                    }),
                )?;
                let rest = std::mem::take(&mut *buf.borrow_mut());
                if !stopped.get() && !rest.is_empty() {
                    (k.borrow_mut())(self, &slot(Value::list(rest)))?;
                }
                Ok(())
            }
            mut leaf => {
                while let Some(x) = self.seq_next(&mut leaf)? {
                    if !k(self, &slot(x))? {
                        break;
                    }
                }
                Ok(())
            }
        }
    }

    /// Passes `k` an element created just for it. If `k` didn't keep it,
    /// it's destroyed here.
    fn lend_made(&mut self, y: Value, k: &mut Sink<'p>) -> R<bool> {
        if !self.drops_on {
            return k(self, &slot(y));
        }
        self.untemp(&y);
        let s = slot(y);
        let mut r = k(self, &s);
        let x = self.release_slot(&s);
        self.unwind(&mut r, x);
        r
    }

    /// Runs a sequence or lending function, with `k` receiving what it yields.
    /// Returns the function's own result: the error of a `Lend<T>!` function that
    /// didn't get to lend.
    pub fn drive_gen(
        &mut self,
        f: DefId,
        me: Option<Slot>,
        args: Vec<Slot>,
        k: Sink<'p>,
    ) -> R<Value> {
        let target = self.next_gen;
        self.next_gen += 1;
        let own = self.p.fn_sigs.get(&f).is_some_and(|s| {
            matches!(
                self.p.types.get(s.ret),
                Ty::Seq(_, zex_syntax::ast::Mode::Own)
            )
        });
        self.gens.push(GenCx {
            own,
            target,
            base: self.frames.len(),
            sink: Some(k),
        });
        let r = self.call_user(f, me, args);
        if let Some(i) = self.gens.iter().rposition(|g| g.target == target) {
            self.gens.remove(i);
        }
        match r {
            Err(Flow::Escape(t, flow)) if t == target => match flow {
                None => Ok(Value::Void),
                Some(f) => Err(*f),
            },
            r => r,
        }
    }

    /// `yield`: hands the slot to the consumer of the innermost sequence or lending
    /// function, with that function's frames set aside.
    pub fn yield_slot(&mut self, s: &Slot) -> R<()> {
        let Some(mut g) = self.gens.pop() else {
            return self.panic("internal error: `yield` outside a sequence function");
        };
        let saved = self.frames.split_off(g.base);
        let mut k = g.sink.take();
        let r = match &mut k {
            Some(k) => k(self, s),
            None => Ok(true),
        };
        self.frames.extend(saved);
        g.sink = k;
        let target = g.target;
        self.gens.push(g);
        match r {
            Ok(true) => Ok(()),
            Ok(false) => Err(Flow::Escape(target, None)),
            Err(f @ Flow::Panic(..)) => Err(f),
            Err(f) => Err(Flow::Escape(target, Some(Box::new(f)))),
        }
    }

    pub fn seq_collect(&mut self, s: SeqState) -> R<Vec<Value>> {
        let out: Rc<RefCell<Vec<Value>>> = Rc::default();
        let o2 = out.clone();
        self.drive(
            s,
            sink(move |_, x| {
                o2.borrow_mut().push(x.borrow().clone());
                Ok(true)
            }),
        )?;
        let v = std::mem::take(&mut *out.borrow_mut());
        Ok(v)
    }

    /// Collects the elements to keep them. Lent ones are copied.
    fn seq_take(&mut self, s: SeqState) -> R<Vec<Value>> {
        let out: Rc<RefCell<Vec<Value>>> = Rc::default();
        let o2 = out.clone();
        let r = self.drive(
            s,
            sink(move |me, x| {
                let x = me.keep_item(x)?;
                o2.borrow_mut().push(x);
                Ok(true)
            }),
        );
        let v = std::mem::take(&mut *out.borrow_mut());
        match r {
            Ok(()) => Ok(v),
            Err(f) => self.lose(v, false, f),
        }
    }

    /// Collects the entries that `entry` makes from the elements, to keep them.
    fn seq_map(&mut self, s: SeqState, entry: impl Fn(Value) -> (Value, Value) + 'p) -> R<MapData> {
        let out = Rc::new(MapObj::new(MapData::default()));
        let o2 = out.clone();
        let r = self.drive(
            s,
            sink(move |me, x| {
                let x = me.keep_item(x)?;
                let (k, v) = entry(x);
                let old = match me.put_key(&o2, k.clone(), v.clone()) {
                    Ok(old) => old,
                    Err(f) => return me.lose(vec![k, v], true, f),
                };
                drop(v);
                if me.drops_on {
                    // The existing key stays.
                    let end = me.release_all(old.into_iter().collect());
                    let x = me.release(k);
                    end.and(x)?;
                }
                Ok(true)
            }),
        );
        let d = std::mem::take(&mut *out.data.borrow_mut());
        match r {
            Ok(()) => Ok(d),
            Err(f) => self.lose(vec![Value::Map(Rc::new(MapObj::new(d)))], false, f),
        }
    }

    /// Calls `f` for each element until it says stop.
    pub fn seq_each(
        &mut self,
        s: SeqState,
        mut f: impl FnMut(&mut Interp<'p>, Value) -> R<bool> + 'p,
    ) -> R<()> {
        self.drive(
            s,
            sink(move |me, x| {
                let v = x.borrow().clone();
                f(me, v)
            }),
        )
    }

    /// A method call on a `Seq` (spec §14).
    pub fn seq_method(
        &mut self,
        recv: Value,
        name: &str,
        args: Vec<Value>,
        ret: Option<TyId>,
    ) -> R<Value> {
        let s = self.make_seq(recv)?;
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Void);
        let b = |s: SeqState| Box::new(s);
        Ok(match name {
            "map" => Value::seq(SeqState::Map(b(s), arg(0))),
            "filter" => Value::seq(SeqState::Filter(b(s), arg(0))),
            "take_while" => Value::seq(SeqState::TakeWhile(b(s), arg(0), false)),
            "skip_while" => Value::seq(SeqState::SkipWhile(b(s), arg(0), true)),
            "take" => Value::seq(SeqState::Take(b(s), arg(0).as_int())),
            "skip" => Value::seq(SeqState::Skip(b(s), arg(0).as_int())),
            "enumerate" => Value::seq(SeqState::Enumerate(b(s), 0)),
            "flat_map" => Value::seq(SeqState::FlatMap {
                inner: b(s),
                f: arg(0),
                buf: Vec::new(),
                i: 0,
            }),
            "chunks" => {
                let n = arg(0).as_int();
                if n <= 0 {
                    return self.panic(format!("chunk size must be positive, found {n}"));
                }
                Value::seq(SeqState::Chunks(b(s), n as usize))
            }
            "to_list" => Value::list(self.seq_take(s)?),
            "to_set" => {
                let d = self.seq_map(s, |x| (x, Value::Void))?;
                Value::Set(Rc::new(MapObj::new(d)))
            }
            "to_map" => {
                let d = self.seq_map(s, |x| match &x {
                    Value::Tuple(t) if t.len() == 2 => (t[0].clone(), t[1].clone()),
                    _ => (x, Value::Void),
                })?;
                Value::Map(Rc::new(MapObj::new(d)))
            }
            "fold" => {
                let acc = Rc::new(RefCell::new(arg(0)));
                let f = arg(1);
                let a2 = acc.clone();
                self.seq_each(s, move |me, x| {
                    let old = a2.replace(Value::Void);
                    let new = me.call_value(&f, vec![old, x])?;
                    *a2.borrow_mut() = new;
                    Ok(true)
                })?;
                acc.replace(Value::Void)
            }
            "count" => {
                let n = Rc::new(Cell::new(0i128));
                let n2 = n.clone();
                self.seq_each(s, move |_, _| {
                    n2.set(n2.get() + 1);
                    Ok(true)
                })?;
                Value::int(n.get())
            }
            "sum" => {
                let mut acc: Option<Value> = None;
                for x in self.seq_collect(s)? {
                    acc = Some(match acc {
                        None => x,
                        Some(a) => self.arith(zex_syntax::ast::BinOp::Add, a, x)?,
                    });
                }
                match acc {
                    Some(a) => a,
                    None => self.zero_of(ret),
                }
            }
            "min" | "max" | "first" | "last" | "find" => {
                let f = arg(0);
                let want = name.to_string();
                let out = Rc::new(RefCell::new(Value::None));
                let o2 = out.clone();
                let r = self.drive(
                    s,
                    sink(move |me, x| {
                        let v = x.borrow().clone();
                        let best = o2.borrow().clone();
                        let take = match &*want {
                            "find" => me.call_value(&f, vec![v])?.as_bool(),
                            "min" | "max" if !matches!(best, Value::None) => {
                                let c = me.compare(&v, &best)?;
                                drop(v);
                                if want == "min" {
                                    c < 0
                                } else {
                                    c > 0
                                }
                            }
                            _ => {
                                drop(v);
                                true
                            }
                        };
                        drop(best);
                        if take {
                            let x = me.keep_item(x)?;
                            let old = o2.replace(x);
                            if me.drops_on {
                                me.release(old)?;
                            }
                        }
                        Ok(!take || !matches!(&*want, "first" | "find"))
                    }),
                );
                let v = out.replace(Value::None);
                match r {
                    Ok(()) => v,
                    Err(f) => return self.lose(vec![v], false, f),
                }
            }
            "any" | "all" => {
                let f = arg(0);
                let want = name == "any";
                let hit = Rc::new(Cell::new(false));
                let h2 = hit.clone();
                self.seq_each(s, move |me, x| {
                    if me.call_value(&f, vec![x])?.as_bool() == want {
                        h2.set(true);
                        return Ok(false);
                    }
                    Ok(true)
                })?;
                Value::Bool(if hit.get() { want } else { !want })
            }
            "join" => {
                let sep = arg(0).as_str();
                let parts: Vec<String> = self
                    .seq_collect(s)?
                    .iter()
                    .map(|x| x.as_str().to_string())
                    .collect();
                Value::str(&parts.join(&sep))
            }
            "each" => {
                let f = arg(0);
                self.seq_each(s, move |me, x| {
                    me.call_value(&f, vec![x])?;
                    Ok(true)
                })?;
                Value::Void
            }
            _ => return self.panic(format!("no method `{name}` on a sequence")),
        })
    }

    /// Sum of an empty sequence: zero of the result type.
    pub fn zero_of(&self, t: Option<TyId>) -> Value {
        match t.map(|t| self.ty(self.base_ty(t))) {
            Some(Ty::Int(k)) => Value::Int(0, *k),
            Some(Ty::F64) => Value::Float(0.0, false),
            Some(Ty::F32) => Value::Float(0.0, true),
            Some(Ty::Duration) => Value::Duration(0),
            Some(Ty::Size) => Value::Size(0),
            _ => Value::int(0),
        }
    }
}
