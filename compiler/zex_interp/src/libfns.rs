//! Library functions that are implemented here because their bodies
//! access raw memory. We do to the interpreter's values what a native
//! program does to memory.

use std::rc::Rc;

use zex_check::program::DefKind;
use zex_check::types::{DefId, IntK};

use crate::value::{slot, AdtObj, ListObj, Value};
use crate::{Flow, Interp, R};

#[derive(Clone, Copy)]
pub enum LibFn {
    /// `std.hash.Hasher`: `add`, `add_bytes`, `finish`.
    Add,
    AddBytes,
    Finish,
    /// `std.collections.Heap`: `swap` and `less` on the heap's list.
    HeapSwap,
    HeapLess,
    /// `alloc.list`: the interpreter has no list capacity, so this only checks whether
    /// it would fit under the memory limit.
    ListReserve,
    ListTryReserve,
    ListTryPush,
    ListTryInsert,
    ListWithRoom,
    ListZeros,
    ListSplitOff,
    ListAppendAll,
    ListAppendSlice,
    /// `alloc.list`: turns a list of bytes into a string or `bytes`.
    ListBytesOf,
    ListAppendStr,
    /// `alloc.text.apart`: a string's memory isn't visible here.
    TextApart,
    /// `std.test.expect_panic`.
    ExpectPanic,
    /// `std.proc.exit`: runs no `defer` and no `drop`, but
    /// flushes the output.
    ProcExit,
    /// `std.io`: functions that copy bytes in memory.
    ReadAll,
    BufRead,
    BufReadLine,
    BufReadUntil,
    BufWrite,
    BytesRead,
}

/// `PIECE` from `std.io`.
const PIECE: i128 = 64 * 1024;

fn byte(v: &Value) -> u8 {
    v.as_int() as u8
}

fn u8v(b: u8) -> Value {
    Value::Int(i128::from(b), IntK::U8)
}

impl<'p> Interp<'p> {
    /// Looks up `Hasher` and the library functions implemented here.
    pub fn find_lib_fns(&mut self) {
        let p = self.p;
        for (i, d) in p.defs.iter().enumerate() {
            if let (DefKind::Type { .. }, true, "OutOfMemory") = (
                &d.kind,
                p.modules[d.module].lib_named("alloc.block"),
                d.name.as_str(),
            ) {
                self.out_of_memory = Some(DefId(i as u32));
            }
            let (module, owner) = match d.kind {
                DefKind::Method { owner, .. } => {
                    let o = p.def(owner);
                    (o.module, Some((owner, o.name.as_str())))
                }
                DefKind::IfaceMethod { owner, .. } => {
                    let o = p.def(owner);
                    (o.module, Some((owner, o.name.as_str())))
                }
                DefKind::Fn { .. } => (d.module, None),
                _ => continue,
            };
            // A user module can have the same name.
            if !p.modules[module].is_lib {
                continue;
            }
            let f = match (p.modules[module].name.as_str(), owner, d.name.as_str()) {
                // We do run the body of this one. We only look it up for the
                // interpreter's own messages.
                ("alloc.text", None, "shown") => {
                    self.shown_fn = Some(DefId(i as u32));
                    continue;
                }
                ("std.hash", Some((o, "Hasher")), name) => {
                    self.hasher = Some(o);
                    match name {
                        "add" => LibFn::Add,
                        "add_bytes" => LibFn::AddBytes,
                        "finish" => LibFn::Finish,
                        _ => continue,
                    }
                }
                ("std.collections", Some((_, "Heap")), "swap") => LibFn::HeapSwap,
                ("std.collections", Some((_, "Heap")), "less") => LibFn::HeapLess,
                ("alloc.list", Some((_, "List")), name) => match name {
                    "reserve" => LibFn::ListReserve,
                    "try_reserve" => LibFn::ListTryReserve,
                    "try_push" => LibFn::ListTryPush,
                    "try_insert" => LibFn::ListTryInsert,
                    _ => continue,
                },
                ("alloc.text", None, "apart") => LibFn::TextApart,
                ("std.test", None, "expect_panic") => LibFn::ExpectPanic,
                ("std.proc", None, "exit") => LibFn::ProcExit,
                ("std.io", Some((_, "Reader")), "read_all") => LibFn::ReadAll,
                ("std.io", Some((_, "BufReader")), name) => match name {
                    "read" => LibFn::BufRead,
                    "read_line" => LibFn::BufReadLine,
                    "read_until" => LibFn::BufReadUntil,
                    _ => continue,
                },
                ("std.io", Some((_, "BufWriter")), "write") => LibFn::BufWrite,
                ("std.io", Some((_, "Bytes")), "read") => LibFn::BytesRead,
                ("alloc.list", None, name) => match name {
                    "with_room" => LibFn::ListWithRoom,
                    "zeros" => LibFn::ListZeros,
                    "split_off" => LibFn::ListSplitOff,
                    "append_all" => LibFn::ListAppendAll,
                    "append_slice" => LibFn::ListAppendSlice,
                    "bytes_of" => LibFn::ListBytesOf,
                    "append_str" => LibFn::ListAppendStr,
                    _ => continue,
                },
                _ => continue,
            };
            self.lib_fns.insert(DefId(i as u32), f);
        }
    }

    /// Whether a native list with `n` elements, of the type used by the running call,
    /// would fit under the memory limit (`ZEX_MEM_MB`, same as for the compiler). Goes
    /// by the native size of the elements. `lib_fn` below runs `f` with the receiver
    /// `me`, if it's a method, and the arguments.
    fn native_fits(&mut self, n: i128) -> bool {
        let each = self.elem_bytes();
        let bytes = u128::try_from(n.max(0)).unwrap_or(0).saturating_mul(each);
        bytes <= zex_syntax::limits::memory_room() as u128
    }

    pub fn lib_fn(&mut self, f: LibFn, me: Option<Value>, args: Vec<Value>) -> R<Value> {
        let me = match me {
            Some(v) => Some(self.seen(v)?),
            None => None,
        };
        let list = |v: Option<&Value>| match v.map(|v| v.clone().unshare()) {
            Some(Value::List(l)) => Some(l),
            _ => None,
        };
        match f {
            LibFn::Add | LibFn::AddBytes | LibFn::Finish => match me {
                Some(me) => self.hasher_fn(f, &me, &args),
                None => self.panic("internal error: a hasher without itself"),
            },
            LibFn::HeapSwap | LibFn::HeapLess => {
                let items = match me.map(Value::unshare) {
                    Some(Value::Adt(a)) => a.borrow().fields.first().cloned(),
                    _ => None,
                };
                let (Some(l), [i, j]) = (list(items.as_ref()), &args[..]) else {
                    return self.panic("internal error: a heap without its list");
                };
                let (i, j) = (i.as_int() as usize, j.as_int() as usize);
                if let LibFn::HeapSwap = f {
                    l.items.borrow_mut().swap(i, j);
                    return Ok(Value::Void);
                }
                let (a, b) = {
                    let v = l.items.borrow();
                    (v[i].clone(), v[j].clone())
                };
                Ok(Value::Bool(self.compare(&a, &b)? < 0))
            }
            // If `f` panics, catch it without printing anything,
            // like `zx_catch`.
            LibFn::ExpectPanic => {
                let span = self.span;
                let f = args.into_iter().next().unwrap_or(Value::Void);
                self.catching += 1;
                let r = self.call_value(&f, Vec::new());
                self.catching -= 1;
                match r {
                    Err(Flow::Panic(m, _)) => {
                        self.unwinding = None;
                        Ok(Value::str(&m))
                    }
                    Err(f) => Err(f),
                    Ok(_) => {
                        self.span = span;
                        self.panic("expected a panic, and there was none")
                    }
                }
            }
            LibFn::ReadAll
            | LibFn::BufRead
            | LibFn::BufReadLine
            | LibFn::BufReadUntil
            | LibFn::BufWrite
            | LibFn::BytesRead => {
                let Some(me) = me.map(Value::unshare) else {
                    return self.panic("internal error: a reader without itself");
                };
                self.io_fn(f, me, args)
            }
            LibFn::ProcExit => {
                let code = args.into_iter().next().unwrap_or(Value::int(0));
                // `code.to_i32()`, which panics if it doesn't fit.
                let code = self.builtin_method(code, "to_i32", Vec::new(), None)?;
                self.flush();
                std::process::exit(code.as_int() as i32)
            }
            LibFn::ListReserve | LibFn::ListTryReserve => {
                // What a native list would allocate: room for the current
                // values plus `more`, at their native size and not at the
                // size of our values.
                let held = list(me.as_ref()).map_or(0, |l| l.items.borrow().len());
                let more = args.first().map_or(0, Value::as_int);
                let n = more.saturating_add(held as i128);
                if self.native_fits(n) {
                    return Ok(Value::Void);
                }
                match (f, self.out_of_memory) {
                    (LibFn::ListTryReserve, Some(ty)) => Ok(Value::Fail(Rc::new(Value::Adt(
                        Rc::new(std::cell::RefCell::new(AdtObj {
                            ty,
                            variant: None,
                            fields: Vec::new(),
                            of: None,
                        })),
                    )))),
                    _ => self.panic("out of memory"),
                }
            }
            LibFn::ListTryPush | LibFn::ListTryInsert => {
                let Some(me) = me else {
                    return self.panic("internal error: a list method without its list");
                };
                let name = if let LibFn::ListTryPush = f {
                    "push"
                } else {
                    "insert"
                };
                self.builtin_method(me, name, args, None)?;
                Ok(Value::Void)
            }
            LibFn::ListWithRoom => {
                // Nothing is created here; this is what a native list would allocate.
                let n = args.first().map_or(0, Value::as_int);
                if !self.native_fits(n) {
                    return self.panic("out of memory");
                }
                Ok(Value::list(Vec::new()))
            }
            LibFn::ListZeros => {
                let n = args.first().map_or(0, Value::as_int).max(0);
                self.want_memory(n, std::mem::size_of::<Value>())?;
                let n = n as usize;
                Ok(Value::list(vec![Value::Int(0, IntK::U8); n]))
            }
            LibFn::ListSplitOff => {
                let args: Vec<Value> = args.into_iter().map(|v| self.seen(v)).collect::<R<_>>()?;
                let (Some(l), Some(i)) = (list(args.first()), args.get(1)) else {
                    return self.panic("internal error: `split_off` without a list");
                };
                let n = l.items.borrow().len();
                let i = i.as_int();
                if i < 0 || i > n as i128 {
                    return self.panic(format!("index out of range: {i}, length {n}"));
                }
                let rest = l.items.borrow_mut().split_off(i as usize);
                Ok(Value::list(rest))
            }
            LibFn::ListAppendAll => {
                let args: Vec<Value> = args.into_iter().map(|v| self.seen(v)).collect::<R<_>>()?;
                let (Some(l), Some(from)) = (list(args.first()), list(args.get(1))) else {
                    return self.panic("internal error: `append_all` without two lists");
                };
                let moved = std::mem::take(&mut *from.items.borrow_mut());
                l.items.borrow_mut().extend(moved);
                Ok(Value::Void)
            }
            LibFn::ListAppendSlice => {
                let args: Vec<Value> = args.into_iter().map(|v| self.seen(v)).collect::<R<_>>()?;
                let part = match args.get(1) {
                    Some(v) => self.view_parts(v)?,
                    None => None,
                };
                let (Some(l), Some((from, a, b))) = (list(args.first()), part) else {
                    return self.panic("internal error: `append_slice` without a list and a slice");
                };
                let items = from.items.borrow()[a..b].to_vec();
                let items = self.copy_all(&items, false)?;
                l.items.borrow_mut().extend(items);
                Ok(Value::Void)
            }
            LibFn::ListBytesOf => {
                let args: Vec<Value> = args.into_iter().map(|v| self.seen(v)).collect::<R<_>>()?;
                let Some(l) = list(args.first()) else {
                    return self.panic("internal error: `bytes_of` without a list");
                };
                let out: Vec<u8> = l.items.borrow().iter().map(byte).collect();
                Ok(Value::Bytes(Rc::from(out)))
            }
            LibFn::ListAppendStr => {
                let args: Vec<Value> = args.into_iter().map(|v| self.seen(v)).collect::<R<_>>()?;
                let (Some(l), Some(Value::Str(s))) = (list(args.first()), args.get(1)) else {
                    return self.panic("internal error: `append_str` without a list and a text");
                };
                l.items.borrow_mut().extend(s.bytes().map(u8v));
                Ok(Value::Void)
            }
            LibFn::TextApart => {
                let Some(v) = args.into_iter().next() else {
                    return self.panic("internal error: `apart` without a text");
                };
                match self.seen(v)? {
                    Value::Str(s) => Ok(Value::Str(s)),
                    _ => self.panic("internal error: `apart` without a text"),
                }
            }
        }
    }

    /// `std.io` functions that copy bytes, on the lists behind the views.
    fn io_fn(&mut self, f: LibFn, me: Value, args: Vec<Value>) -> R<Value> {
        let a0 = args.first().cloned().unwrap_or(Value::Void);
        match f {
            LibFn::ReadAll => {
                let piece = Value::list(vec![u8v(0); PIECE as usize]);
                let mut out = Vec::new();
                loop {
                    let into = self.make_view(self.p.wk.slice_mut, piece.clone(), 0, PIECE)?;
                    let r = self.call_named(&me, "read", vec![into])?;
                    let n = match self.real(r, PIECE) {
                        Ok(n) => n,
                        Err(e) => return Ok(e),
                    };
                    if n == 0 {
                        break;
                    }
                    if let Value::List(l) = &piece {
                        out.extend(l.items.borrow()[..n].iter().map(byte));
                    }
                }
                Ok(Value::Bytes(Rc::from(out)))
            }
            LibFn::BufRead => {
                let Some((l, lo, hi)) = self.view_parts(&a0)? else {
                    return self.panic("internal error: `read` without a view");
                };
                let (at, end) = (self.int_field(&me, "at"), self.int_field(&me, "end"));
                let len = (hi - lo) as i128;
                if at == end && len >= PIECE {
                    let inner = self.field_of(&me, "inner")?;
                    let r = self.call_named(&inner, "read", vec![a0])?;
                    return Ok(self
                        .real(r, len)
                        .map_or_else(|e| e, |n| Value::int(n as i128)));
                }
                match self.call_named(&me, "more", Vec::new())? {
                    Value::Bool(true) => {}
                    Value::Bool(false) => return Ok(Value::int(0)),
                    e => return Ok(e),
                }
                let (at, end) = (self.int_field(&me, "at"), self.int_field(&me, "end"));
                let n = len.min(end - at) as usize;
                if let Value::List(p) = self.field_of(&me, "piece")? {
                    let from: Vec<Value> = p.items.borrow()[at as usize..][..n].to_vec();
                    l.items.borrow_mut()[lo..lo + n].clone_from_slice(&from);
                }
                self.set_int_field(&me, "at", at + n as i128);
                Ok(Value::int(n as i128))
            }
            LibFn::BufReadLine | LibFn::BufReadUntil => {
                let b = if let LibFn::BufReadLine = f {
                    b'\n'
                } else {
                    byte(&a0)
                };
                let mut out = Vec::new();
                let mut any = false;
                loop {
                    match self.call_named(&me, "more", Vec::new())? {
                        Value::Bool(true) => {}
                        Value::Bool(false) => break,
                        e => return Ok(e),
                    }
                    any = true;
                    let (at, end) = (self.int_field(&me, "at"), self.int_field(&me, "end"));
                    let Value::List(p) = self.field_of(&me, "piece")? else {
                        return self.panic("internal error: a reader without its piece");
                    };
                    let part: Vec<u8> = p.items.borrow()[at as usize..end as usize]
                        .iter()
                        .map(byte)
                        .collect();
                    let k = part.iter().position(|&x| x == b).map(|i| i + 1);
                    let take = k.unwrap_or(part.len());
                    out.extend_from_slice(&part[..take]);
                    self.set_int_field(&me, "at", at + take as i128);
                    if k.is_some() {
                        break;
                    }
                }
                if !any {
                    return Ok(Value::None);
                }
                if let LibFn::BufReadUntil = f {
                    return Ok(Value::Bytes(Rc::from(out)));
                }
                let Ok(mut line) = String::from_utf8(out) else {
                    return Ok(self.fail_simple("the line is not valid UTF-8"));
                };
                if line.ends_with("\r\n") {
                    line.truncate(line.len() - 2);
                } else if line.ends_with('\n') {
                    line.pop();
                }
                Ok(Value::str(&line))
            }
            LibFn::BufWrite => {
                let Some((l, lo, hi)) = self.view_parts(&a0)? else {
                    return self.panic("internal error: `write` without a view");
                };
                let n = hi - lo;
                let Value::List(kept) = self.field_of(&me, "kept")? else {
                    return self.panic("internal error: a writer without its list");
                };
                if kept.items.borrow().len() + n > PIECE as usize {
                    let r = self.call_named(&me, "pass", Vec::new())?;
                    if let Value::Fail(_) = r {
                        return Ok(r);
                    }
                }
                if n as i128 >= PIECE {
                    let inner = self.field_of(&me, "inner")?;
                    let r = self.call_named(&inner, "write", vec![a0])?;
                    return Ok(self
                        .real(r, n as i128)
                        .map_or_else(|e| e, |n| Value::int(n as i128)));
                }
                let from: Vec<Value> = l.items.borrow()[lo..hi].to_vec();
                kept.items.borrow_mut().extend(from);
                Ok(Value::int(n as i128))
            }
            LibFn::BytesRead => {
                let Some((l, lo, hi)) = self.view_parts(&a0)? else {
                    return self.panic("internal error: `read` without a view");
                };
                let Value::Bytes(data) = self.field_of(&me, "data")? else {
                    return self.panic("internal error: `Bytes` without its bytes");
                };
                let at = self.int_field(&me, "at") as usize;
                let n = (hi - lo).min(data.len() - at);
                let from: Vec<Value> = data[at..at + n].iter().map(|&x| u8v(x)).collect();
                l.items.borrow_mut()[lo..lo + n].clone_from_slice(&from);
                self.set_int_field(&me, "at", (at + n) as i128);
                Ok(Value::int(n as i128))
            }
            _ => Ok(Value::Void),
        }
    }

    /// The list and bounds behind a view (`Slice`, `SliceMut`). If it was created by
    /// its constructor, its `mut` field holds the borrowed place.
    fn view_parts(&mut self, v: &Value) -> R<Option<(Rc<ListObj>, usize, usize)>> {
        let Value::Adt(a) = v else { return Ok(None) };
        let fields = a.borrow().fields.clone();
        let items = match fields.first() {
            Some(x) => self.seen(x.clone())?,
            None => return Ok(None),
        };
        Ok(match (items, fields.get(1), fields.get(2)) {
            (Value::List(l), Some(lo), Some(hi)) => {
                Some((l, lo.as_int() as usize, hi.as_int() as usize))
            }
            _ => None,
        })
    }

    /// `real` from `std.io`: what a reader or writer returned, or the error.
    fn real(&mut self, r: Value, most: i128) -> Result<usize, Value> {
        if let Value::Fail(_) = r {
            return Err(r);
        }
        let n = r.as_int();
        if n < 0 || n > most {
            return Err(self.fail_simple(&format!("a reader or writer said {n} of {most} bytes")));
        }
        Ok(n as usize)
    }

    /// Calls method `name` on `me`, a value of a user type.
    fn call_named(&mut self, me: &Value, name: &str, args: Vec<Value>) -> R<Value> {
        let me = self.seen(me.clone())?;
        let m = match &me.clone().unshare() {
            Value::Adt(a) => {
                let ty = a.borrow().ty;
                self.user_method(ty, name)
            }
            _ => None,
        };
        let Some(m) = m else {
            return self.panic(format!("internal error: no method `{name}`"));
        };
        self.call_user(m, Some(slot(me)), args.into_iter().map(slot).collect())
    }

    fn int_field(&mut self, me: &Value, name: &str) -> i128 {
        self.field_of(me, name).map_or(0, |v| v.as_int())
    }

    fn set_int_field(&mut self, me: &Value, name: &str, n: i128) {
        if let Value::Adt(a) = me {
            if let Some(i) = self.field_index(a, name) {
                a.borrow_mut().fields[i] = Value::int(n);
            }
        }
    }
}
