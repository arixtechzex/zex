//! Destruction of values (spec §16.1, §17).
//!
//! Values are shared with `Rc`, so clearing a place destroys its value only
//! if that was the last reference. Borrow names just hold one more
//! reference and never trigger destruction; the checker makes sure they
//! don't outlive the owner. Owners are cleared at the end of their block,
//! and owned parameters at the end of the call. Values created by a
//! statement (results of calls, literals, moved values, values it
//! overwrote) go at the end of that statement.
//!
//! None of this runs unless some type implements `Drop`. Without one, nobody can
//! observe the destruction of a value.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use zex_own::LocalKind;
use zex_syntax::ast::{Block, Mode, NodeId, PatKind, Pattern, StmtKind};

use crate::seq::SeqState;
use crate::value::{slot, AdtObj, ListObj, MapData, MapObj, Slot, Value};
use crate::{Flow, Interp, R};

/// Whether both are the same shared object.
pub fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Adt(x), Value::Adt(y)) => Rc::ptr_eq(x, y),
        (Value::List(x), Value::List(y)) => Rc::ptr_eq(x, y),
        (Value::Map(x), Value::Map(y)) | (Value::Set(x), Value::Set(y)) => Rc::ptr_eq(x, y),
        (Value::Tuple(x), Value::Tuple(y)) => Rc::ptr_eq(x, y),
        (Value::Closure(x), Value::Closure(y)) => Rc::ptr_eq(x, y),
        (Value::Fail(x), Value::Fail(y)) => Rc::ptr_eq(x, y),
        (Value::Shared(x), Value::Shared(y)) => Rc::ptr_eq(x, y),
        (Value::Cell(x), Value::Cell(y)) => Rc::ptr_eq(x, y),
        _ => false,
    }
}

/// Whether destroying the value can run user code, i.e. it might contain a `Drop` value.
pub fn may_hold(v: &Value) -> bool {
    matches!(
        v,
        Value::Adt(_)
            | Value::List(_)
            | Value::Map(_)
            | Value::Set(_)
            | Value::Tuple(_)
            | Value::Closure(_)
            | Value::Fail(_)
            | Value::Shared(_)
            | Value::Cell(_)
            | Value::Seq(_)
    )
}

/// For a value that has an owner: its reference count and address.
fn refs(v: &Value) -> Option<(usize, *const ())> {
    fn of<T: ?Sized>(x: &Rc<T>) -> Option<(usize, *const ())> {
        Some((Rc::strong_count(x), Rc::as_ptr(x).cast()))
    }
    match v {
        Value::Adt(x) => of(x),
        Value::List(x) => of(x),
        Value::Map(x) | Value::Set(x) => of(x),
        Value::Tuple(x) => of(x),
        Value::Closure(x) => of(x),
        Value::Fail(x) => of(x),
        Value::Shared(x) => of(x),
        Value::Cell(x) => of(x),
        Value::Seq(x) => of(x),
        _ => None,
    }
}

/// Whether `v` is the only reference to a value that has an owner.
fn only_ref(v: &Value) -> bool {
    refs(v).is_some_and(|(n, _)| n == 1)
}

/// Results that can be in flight when a panic in clean-up code takes over.
pub trait Carried {
    fn value(self) -> Option<Value>;
}

impl Carried for () {
    fn value(self) -> Option<Value> {
        None
    }
}

impl Carried for bool {
    fn value(self) -> Option<Value> {
        None
    }
}

impl Carried for Value {
    fn value(self) -> Option<Value> {
        Some(self)
    }
}

impl<'p> Interp<'p> {
    // ---- temporaries

    /// Records a value created by the running statement.
    pub fn temp(&self, v: &Value) {
        if self.drops_on && may_hold(v) {
            self.temps.borrow_mut().push(v.clone());
        }
    }

    /// Removes the latest record of `v`, because Rust code now owns it and will
    /// destroy it explicitly.
    pub fn untemp(&self, v: &Value) {
        let mut ts = self.temps.borrow_mut();
        if let Some(i) = ts.iter().rposition(|t| same(t, v)) {
            ts.remove(i);
        }
    }

    /// Records `v` as the result of a `match`, an `if` or a block. The arm that created
    /// it may have recorded it already. With two records, a parameter that receives it
    /// wouldn't be destroyed at the end of the call. (For a `shared` value, each handle
    /// does have its own record.)
    pub fn given_on(&self, v: &Value) {
        if self.drops_on && may_hold(v) {
            if !matches!(v, Value::Shared(_)) {
                self.untemp(v);
            }
            self.temp(v);
        }
    }

    /// Destroys a value that was just removed from its place. If a name that borrowed it is still
    /// used in this statement, that happens at the end of the statement, otherwise right away.
    pub fn end_here(&mut self, v: Value) -> R<()> {
        if !self.drops_on || !may_hold(&v) {
            return Ok(());
        }
        // Each handle of a `shared` value has its own record.
        // Leave those of the other handles to the statements
        // that created them.
        if !matches!(v, Value::Shared(_)) {
            self.temps.borrow_mut().retain(|t| !same(t, &v));
        }
        if only_ref(&v) {
            return self.release(v);
        }
        self.temp(&v);
        Ok(())
    }

    pub fn temps_mark(&self) -> usize {
        self.temps.borrow().len()
    }

    /// Ends a statement: destroys the values it created that nobody holds any more,
    /// newest first. If the statement produces a value, `r` holds on to that.
    pub fn end_stmt<T: Carried>(&mut self, mark: usize, mut r: R<T>) -> R<T> {
        if !self.drops_on {
            return r;
        }
        let ts = {
            let mut t = self.temps.borrow_mut();
            if t.len() <= mark {
                return r;
            }
            t.split_off(mark)
        };
        // Something that became part of another value goes with that one.
        let mut made: HashMap<*const (), usize> = HashMap::new();
        for (_, at) in ts.iter().filter_map(refs) {
            *made.entry(at).or_default() += 1;
        }
        let free = |v: &Value| refs(v).is_some_and(|(n, at)| made.get(&at) == Some(&n));
        let ts: Vec<Value> = ts.into_iter().filter(free).collect();
        for v in ts.into_iter().rev() {
            let x = self.release(v);
            self.unwind(&mut r, x);
        }
        r
    }

    /// Merges `x`, the result of clean-up code, into `r`, the result of the code
    /// before it. If `r` was producing a value, the statement waiting for that
    /// destroys it. (A panic during another one never gets here, since it ends the
    /// program, spec §17.)
    pub fn unwind<T: Carried>(&mut self, r: &mut R<T>, x: R<()>) {
        if let Err(f @ Flow::Panic(..)) = x {
            let old = std::mem::replace(r, Err(f));
            let lost = match old {
                Ok(v) => v.value(),
                Err(Flow::Return(v)) => Some(v),
                Err(_) => None,
            };
            if let Some(v) = lost.filter(|_| self.drops_on) {
                self.temp(&v);
            }
        }
    }

    // ---- destruction

    /// Destroys `v` if this is the last reference to it.
    ///
    /// A chain of a million records is nested a million levels deep. To keep the
    /// interpreter's stack from running out, the parts of each value go on a list
    /// and are destroyed in a loop instead of recursively. The order is what
    /// recursion would give: first the value, then each part in turn along with
    /// everything it holds.
    pub fn release(&mut self, v: Value) -> R<()> {
        self.release_all(vec![v])
    }

    /// Destroys only `v` itself if this is the last reference to it. Returns the parts
    /// that have to be destroyed next, in order.
    fn release_one(&mut self, v: Value) -> (R<()>, Vec<Value>) {
        let none = || (Ok(()), Vec::new());
        match v {
            Value::Adt(a) => {
                if Rc::strong_count(&a) != 1 {
                    return none();
                }
                let ty = a.borrow().ty;
                let mut res = Ok(());
                if self.drop_types.contains(&ty) {
                    if let Some(m) = self.user_method(ty, "drop") {
                        let span = self.span;
                        let r = self.call_user(m, Some(slot(Value::Adt(a.clone()))), Vec::new());
                        self.span = span;
                        if let Err(f @ Flow::Panic(..)) = r {
                            res = Err(f);
                        }
                    }
                }
                let fields = std::mem::take(&mut a.borrow_mut().fields);
                drop(a);
                (res, fields)
            }
            Value::List(l) => {
                if Rc::strong_count(&l) != 1 {
                    return none();
                }
                let items = std::mem::take(&mut *l.items.borrow_mut());
                (Ok(()), items)
            }
            Value::Map(m) | Value::Set(m) => {
                if Rc::strong_count(&m) != 1 {
                    return none();
                }
                let d = std::mem::take(&mut *m.data.borrow_mut());
                let mut items = Vec::with_capacity(d.keys.len() * 2);
                for (k, v) in d.keys.into_iter().zip(d.vals) {
                    items.push(k);
                    items.push(v);
                }
                (Ok(()), items)
            }
            Value::Tuple(t) => {
                if Rc::strong_count(&t) != 1 {
                    return none();
                }
                let items = t.to_vec();
                drop(t);
                (Ok(()), items)
            }
            Value::Fail(e) => match Rc::try_unwrap(e) {
                Ok(inner) => (Ok(()), vec![inner]),
                Err(_) => none(),
            },
            // The contents of a `shared` value are destroyed with the last handle (spec
            // §20.2). From then on weak handles give `none` (spec §20.3).
            Value::Shared(s) => {
                if Rc::strong_count(&s) != 1 {
                    return none();
                }
                let v = s.val.replace(Value::Void);
                drop(s);
                (Ok(()), vec![v])
            }
            Value::Cell(c) => {
                if Rc::strong_count(&c) != 1 {
                    return none();
                }
                let v = c.val.replace(Value::Void);
                drop(c);
                (Ok(()), vec![v])
            }
            // A sequence that isn't walked to the end destroys what it owns: the
            // `own` arguments of a call that hasn't started, and the items it didn't
            // hand out (spec §18.2).
            Value::Seq(q) => {
                if Rc::strong_count(&q) != 1 {
                    return none();
                }
                let st = q.borrow_mut().take();
                match st {
                    Some(st) => (self.release_seq(st), Vec::new()),
                    None => none(),
                }
            }
            Value::Closure(c) => match Rc::try_unwrap(c) {
                Ok(obj) => {
                    let mut caps: Vec<(NodeId, Slot)> = obj.captured.into_iter().collect();
                    caps.sort_by_key(|(id, _)| id.0);
                    let vals = caps
                        .into_iter()
                        .filter(|(_, s)| Rc::strong_count(s) == 1)
                        .map(|(_, s)| s.replace(Value::Void))
                        .collect();
                    (Ok(()), vals)
                }
                Err(_) => none(),
            },
            _ => none(),
        }
    }

    fn release_seq(&mut self, st: SeqState) -> R<()> {
        match st {
            SeqState::Gen { f, me, args } => {
                let mut owned = Vec::new();
                if let Some(sig) = self.p.fn_sigs.get(&f) {
                    if let (Some(Mode::Own), Some(m)) = (sig.self_mode, me) {
                        owned.push(m);
                    }
                    for (pi, a) in sig.params.iter().zip(args) {
                        if pi.mode == Mode::Own {
                            owned.push(a);
                        }
                    }
                }
                let vals = owned
                    .into_iter()
                    .filter(|s| Rc::strong_count(s) == 1)
                    .map(|s| s.replace(Value::Void))
                    .collect();
                self.release_all(vals)
            }
            SeqState::Items { mut items, i } => {
                let rest = items.split_off(i.min(items.len()));
                self.release_all(rest)
            }
            SeqState::Map(inner, f)
            | SeqState::Filter(inner, f)
            | SeqState::TakeWhile(inner, f, _)
            | SeqState::SkipWhile(inner, f, _) => {
                let mut r = self.release_seq(*inner);
                let x = self.release(f);
                self.unwind(&mut r, x);
                r
            }
            SeqState::FlatMap {
                inner,
                f,
                mut buf,
                i,
            } => {
                let mut r = self.release_seq(*inner);
                let x = self.release(f);
                self.unwind(&mut r, x);
                let rest = buf.split_off(i.min(buf.len()));
                let x = self.release_all(rest);
                self.unwind(&mut r, x);
                r
            }
            SeqState::Take(inner, _)
            | SeqState::Skip(inner, _)
            | SeqState::Enumerate(inner, _)
            | SeqState::Chunks(inner, _) => self.release_seq(*inner),
            SeqState::Range { .. } | SeqState::List { .. } | SeqState::MapIter { .. } => Ok(()),
        }
    }

    /// Destroys values in order, all of them, even if one panics.
    pub fn release_all(&mut self, items: Vec<Value>) -> R<()> {
        let mut res = Ok(());
        // The list is a stack: what goes last is at the bottom.
        let mut todo: Vec<Value> = items.into_iter().rev().filter(may_hold).collect();
        while let Some(v) = todo.pop() {
            let (x, parts) = self.release_one(v);
            self.unwind(&mut res, x);
            todo.extend(parts.into_iter().rev().filter(may_hold));
        }
        res
    }

    /// Takes the value out of a slot and destroys it.
    pub fn release_slot(&mut self, s: &Slot) -> R<()> {
        let v = s.replace(Value::Void);
        self.release(v)
    }

    // ---- copies

    /// Copies a value along with its parts, for `clone()` and everything else that
    /// makes copies. Calls the `clone` of types that define one.
    pub fn copy(&mut self, v: &Value) -> R<Value> {
        Ok(match v {
            Value::Adt(a) => {
                let (ty, variant, fields, of) = {
                    let o = a.borrow();
                    if let Some(m) = self.p.own_clone(o.ty) {
                        drop(o);
                        return self.call_user(m, Some(slot(v.clone())), Vec::new());
                    }
                    (o.ty, o.variant, o.fields.clone(), o.of)
                };
                let fields = self.copy_all(&fields, true)?;
                Value::Adt(Rc::new(RefCell::new(AdtObj {
                    ty,
                    variant,
                    fields,
                    of,
                })))
            }
            Value::Tuple(t) => Value::tuple(self.copy_all(t, true)?),
            Value::List(l) => {
                let items = l.items.borrow().clone();
                let items = self.copy_all(&items, false)?;
                Value::List(Rc::new(if l.fixed {
                    ListObj::array(items)
                } else {
                    ListObj::new(items)
                }))
            }
            Value::Map(m) => Value::Map(Rc::new(MapObj::new(self.copy_data(m)?))),
            Value::Set(m) => Value::Set(Rc::new(MapObj::new(self.copy_data(m)?))),
            Value::Fail(e) => Value::Fail(Rc::new(self.copy(e)?)),
            v => v.clone(),
        })
    }

    fn copy_data(&mut self, m: &MapObj) -> R<MapData> {
        let mut out = MapData::default();
        let (ids, keys, vals) = {
            let d = m.data.borrow();
            (d.ids.clone(), d.keys.clone(), d.vals.clone())
        };
        for (id, (k, v)) in ids.into_iter().zip(keys.iter().zip(&vals)) {
            let kv = self.copy_all(&[k.clone(), v.clone()], true);
            match kv {
                Ok(mut kv) => {
                    let v = kv.pop().unwrap_or(Value::Void);
                    let k = kv.pop().unwrap_or(Value::Void);
                    out.add(id, k, v);
                }
                Err(f) => {
                    let all = Value::Map(Rc::new(MapObj::new(out)));
                    return self.lose(vec![all], false, f);
                }
            }
        }
        Ok(out)
    }

    /// Copies `items`. If one of the `clone`s panics, the copies made so far are
    /// destroyed, newest first if `back` is set.
    pub fn copy_all(&mut self, items: &[Value], back: bool) -> R<Vec<Value>> {
        let mut out = Vec::with_capacity(items.len());
        for x in items {
            match self.copy(x) {
                Ok(x) => out.push(x),
                Err(f) => return self.lose(out, back, f),
            }
        }
        Ok(out)
    }

    /// Destroys the values made for something that `f` interrupted.
    pub fn lose<T>(&mut self, mut made: Vec<Value>, back: bool, f: Flow) -> R<T> {
        let mut r: R<()> = Err(f);
        if back {
            made.reverse();
        }
        if self.drops_on {
            let x = self.release_all(made);
            self.unwind(&mut r, x);
        }
        match r {
            Err(f) => Err(f),
            Ok(()) => unreachable!(),
        }
    }

    /// The value in `s`, for someone who wants to keep it. If something else holds it
    /// too then it's only lent, so make a copy.
    pub fn keep_item(&mut self, s: &Slot) -> R<Value> {
        let v = s.borrow().clone();
        self.keep_value(v, 2)
    }

    /// `mine`: number of references to `v` that the caller has.
    pub fn keep_value(&mut self, v: Value, mine: usize) -> R<Value> {
        let held = match &v {
            Value::Closure(_) | Value::Shared(_) | Value::Cell(_) => return Ok(v),
            v => match refs(v) {
                Some((n, _)) => n,
                None => return Ok(v.clone()),
            },
        };
        let temps = self.temps.borrow().iter().filter(|t| same(t, &v)).count();
        if held > mine + temps {
            return self.copy(&v);
        }
        match &v {
            Value::Tuple(t) => {
                let mut out = Vec::with_capacity(t.len());
                for x in t.iter() {
                    match self.keep_value(x.clone(), 2) {
                        Ok(x) => out.push(x),
                        Err(f) => return self.lose(out, true, f),
                    }
                }
                Ok(Value::tuple(out))
            }
            _ => Ok(v),
        }
    }

    /// Drops borrow names that aren't used any more, since what they borrowed can
    /// now change or be destroyed (spec §16.3). A name with the only reference
    /// stays. It names a value created by an `if`, `match` or `else`, and that lives
    /// as long as a variable.
    pub fn forget_borrows(&mut self, live: Option<&Vec<NodeId>>) {
        let Some(f) = self.frames.last_mut() else {
            return;
        };
        let kinds = &self.facts.kinds;
        f.retain(|id, s| {
            kinds.get(id) != Some(&LocalKind::ReadBorrow)
                || live.is_some_and(|l| l.contains(id))
                || only_ref(&s.borrow())
        });
    }

    // ---- scopes

    /// Ends a block's variables, newest first. Owners are destroyed, borrow
    /// names just go away.
    pub fn end_scope(&mut self, b: &'p Block, mut r: R<crate::value::Value>) -> R<Value> {
        let mut ids = Vec::new();
        for st in &b.stmts {
            if let StmtKind::Let { pat, .. } = &st.kind {
                self.pat_ids(pat, &mut ids);
            }
        }
        for id in ids.into_iter().rev() {
            let x = self.forget_local(id);
            self.unwind(&mut r, x);
        }
        r
    }

    /// Releases the reference to a `match`'s value that the interpreter keeps
    /// while an arm runs. As in a native build, the arm's names and the
    /// original place hold it. With our extra reference, an arm that
    /// overwrites the place wouldn't destroy the old value there, and nobody
    /// would do it later either. If nothing else holds the value it belongs to
    /// the `match`, so keep it.
    pub fn let_go(&self, v: &mut Value) {
        if self.drops_on && !only_ref(v) {
            *v = Value::Void;
        }
    }

    /// Ends those parameters of a finished call that neither own their value nor share
    /// the caller's place, last one first, the same way as a borrow name
    /// (`forget_local`). One of them can have the last handle of a `shared` value whose
    /// owner was overwritten by the call; a native build destroys that after the call.
    /// `release` only touches what nobody else holds.
    pub fn end_borrowed(&mut self, borrowed: Vec<Slot>, mut r: R<Value>) -> R<Value> {
        if !self.drops_on {
            return r;
        }
        for s in borrowed.into_iter().rev() {
            if Rc::strong_count(&s) == 1 {
                let x = self.release_slot(&s);
                self.unwind(&mut r, x);
            }
        }
        r
    }

    /// Removes a local from the frame and destroys its value if it's an owner.
    pub fn forget_local(&mut self, id: NodeId) -> R<()> {
        let s = match self.frames.last_mut().and_then(|f| f.remove(&id)) {
            Some(s) => s,
            None => return Ok(()),
        };
        // A `Copy` value can hold the last handle of a `shared` value (spec §20.2), and a
        // borrow can name a value created by an `if`, `match` or `else` (spec §16.2).
        // `release` only touches what nobody else holds.
        let kind = self.facts.kinds.get(&id);
        if kind == Some(&LocalKind::Owner)
            || (matches!(kind, Some(LocalKind::Copy | LocalKind::ReadBorrow))
                && Rc::strong_count(&s) == 1)
        {
            self.release_slot(&s)
        } else {
            Ok(())
        }
    }

    /// Ids of the names a pattern binds, in source order.
    pub fn pat_ids(&self, pat: &'p Pattern, out: &mut Vec<NodeId>) {
        let mut named = Vec::new();
        self.binding_ids(pat, &mut named);
        out.extend(named.into_iter().map(|(_, id)| id));
    }

    /// Removes the parts bound by the pattern from a value consumed by `match own` or
    /// `fix ... = own`, which leaves the names as their only owners. Skips parts that
    /// something else holds.
    pub fn detach(&self, pat: &'p Pattern, v: &mut Value) {
        let p = self.p;
        match (&pat.kind, v) {
            (PatKind::Name(_), v) if !p.pat_variant.contains_key(&pat.id) => {
                *v = Value::Void;
            }
            (PatKind::Ctor { subs, .. }, Value::Adt(a)) if Rc::strong_count(a) == 1 => {
                let idx: Vec<Option<usize>> = subs
                    .iter()
                    .enumerate()
                    .map(|(i, sp)| match &sp.name {
                        Some(n) => self.field_index(a, &n.name),
                        None => Some(i),
                    })
                    .collect();
                let mut o = a.borrow_mut();
                for (sp, i) in subs.iter().zip(idx) {
                    if let Some(f) = i.and_then(|i| o.fields.get_mut(i)) {
                        self.detach(&sp.pat, f);
                    }
                }
            }
            (PatKind::Tuple(ps), Value::Tuple(t)) => {
                if let Some(items) = Rc::get_mut(t) {
                    for (sp, x) in ps.iter().zip(items.iter_mut()) {
                        self.detach(sp, x);
                    }
                }
            }
            _ => {}
        }
    }
}
