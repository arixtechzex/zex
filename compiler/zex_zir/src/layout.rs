//! Size and alignment of types as in the generated C, for 64-bit targets. The C
//! code contains assertions for what we compute here.

use zex_syntax::limits;

use crate::ir::*;

/// Size and alignment in bytes.
pub type Size = (u64, u64);

/// Maximum nesting of layout computations (`Module::layout`).
const MOST_DEPTH: u32 = 10_000;

fn up(n: u64, align: u64) -> u64 {
    n.div_ceil(align).saturating_mul(align)
}

/// Places the parts one after another, with padding as in C.
fn seq(parts: impl IntoIterator<Item = Size>) -> Size {
    let (mut at, mut most) = (0, 1);
    for (s, a) in parts {
        at = up(at, a) + s;
        most = most.max(a);
    }
    (up(at, most), most)
}

/// Places all parts at the same address.
fn union(parts: impl IntoIterator<Item = Size>) -> Size {
    let (mut size, mut most) = (0, 1);
    for (s, a) in parts {
        size = size.max(s);
        most = most.max(a);
    }
    (up(size, most), most)
}

/// Size in bytes of the tag of a choice with `n` variants.
pub fn tag_bytes(n: usize) -> u64 {
    match n {
        0..=256 => 1,
        257..=65536 => 2,
        _ => 4,
    }
}

impl Module {
    /// Whether the choice is nothing but a tag.
    pub fn is_bare(&self, a: AdtId) -> bool {
        matches!(&self.adts[a.ix()].kind, AdtKind::Choice(vs)
            if vs.iter().all(|v| v.fields.is_empty()))
    }

    /// Whether some value of the type can stand for "no value", in which case `T?`
    /// doesn't need a tag.
    pub fn has_niche(&self, t: TyId) -> bool {
        matches!(
            self.ty(t),
            Ty::Ptr(..)
                | Ty::Box(_)
                | Ty::Shared(_)
                | Ty::Weak(_)
                | Ty::FnPtr(..)
                | Ty::CFn(..)
                | Ty::Str
                | Ty::Bytes
                | Ty::List(_)
                | Ty::Map(..)
                | Ty::Set(_)
                | Ty::Dyn(_)
                | Ty::Fn(..)
                | Ty::Seq(..)
        )
    }

    /// The integer type for a choice that's nothing but a tag, and whether it stores
    /// the variant's number rather than its position in the list.
    pub fn tag_int(&self, a: AdtId) -> (IntK, bool) {
        let d = &self.adts[a.ix()];
        let n = match &d.kind {
            AdtKind::Choice(vs) => vs.len(),
            AdtKind::Record(_) => 0,
        };
        match (d.layout.int, tag_bytes(n)) {
            (Some(k), _) => (k, true),
            (None, 1) => (IntK::U8, false),
            (None, 2) => (IntK::U16, false),
            (None, _) => (IntK::U32, false),
        }
    }

    /// The order in which the fields of a record are stored.
    pub fn field_order(&self, a: AdtId, fs: &[FieldDef]) -> Vec<(usize, TyId)> {
        let ts: Vec<TyId> = fs.iter().map(|f| f.ty).collect();
        let l = self.adts[a.ix()].layout;
        if l.c || l.packed {
            ts.into_iter().enumerate().collect()
        } else {
            self.by_align(&ts)
        }
    }

    /// Storage order of fields: largest alignment first.
    pub fn by_align(&self, ts: &[TyId]) -> Vec<(usize, TyId)> {
        let mut v: Vec<(usize, TyId)> = ts.iter().copied().enumerate().collect();
        v.sort_by_key(|&(_, t)| std::cmp::Reverse(self.layout(t).1));
        v
    }

    fn stored(&self, ts: &[TyId]) -> Size {
        seq(self.by_align(ts).into_iter().map(|(_, t)| self.layout(t)))
    }

    /// The block of a `shared T`: strong count, weak count, value.
    pub fn shared_block(&self, t: TyId) -> Size {
        seq([(8, 8), (8, 8), self.layout(t)])
    }

    pub fn layout(&self, t: TyId) -> Size {
        if let Some(&x) = self.known.layout.borrow().get(&t) {
            return x;
        }
        // Types in valid ZIR are never nested this deeply, thanks to `limits::TYPE_DEPTH`
        // and the limit on the parts of instances. If we get here, a type contains itself
        // with no pointer in between, and we'd overflow the stack.
        let depth = self.known.depth.get();
        if depth > MOST_DEPTH {
            limits::stop(
                "internal error: a type holds itself without a pointer in between",
                "this is a fault of the compiler; please report it",
            );
        }
        self.known.depth.set(depth + 1);
        let x = self.find_layout(t);
        self.known.depth.set(depth);
        if x.0 >= limits::VALUE_BYTES {
            limits::stop(
                "a value of this type would have 2^31 bytes or more",
                "use smaller arrays, or a `List`, which is as large as what is in it",
            );
        }
        self.known.layout.borrow_mut().insert(t, x);
        x
    }

    fn find_layout(&self, t: TyId) -> Size {
        const PTR: Size = (8, 8);
        match self.ty(t) {
            Ty::Void | Ty::Never => (0, 1),
            Ty::Bool => (1, 1),
            Ty::Char | Ty::F32 => (4, 4),
            Ty::Int(k) => (u64::from(k.bits() / 8), u64::from(k.bits() / 8)),
            Ty::F64 | Ty::Duration | Ty::Size => (8, 8),
            Ty::Ptr(..)
            | Ty::Raw(_)
            | Ty::Box(_)
            | Ty::Shared(_)
            | Ty::Weak(_)
            | Ty::FnPtr(..)
            | Ty::CFn(..) => PTR,
            Ty::Dyn(_) => (16, 8),
            Ty::Map(..) | Ty::Set(_) => (32, 8),
            Ty::Str | Ty::Bytes | Ty::List(_) | Ty::Fn(..) | Ty::Seq(..) => (24, 8),
            Ty::Tuple(ts) => self.stored(ts),
            Ty::Opt(a) if self.has_niche(*a) => self.layout(*a),
            Ty::Opt(a) => seq([self.layout(*a), (1, 1)]),
            Ty::Res(a, b) => seq([union([self.layout(*a), self.layout(*b)]), (1, 1)]),
            Ty::Range(a) => {
                let x = self.layout(*a);
                seq([x, x, (1, 1)])
            }
            Ty::Array(a, n) => {
                let (s, a) = self.layout(*a);
                (s.saturating_mul(*n), a)
            }
            Ty::Cell(a) => seq([self.layout(*a), (4, 4)]),
            Ty::Adt(id) => match &self.adts[id.ix()].kind {
                AdtKind::Record(fs) => {
                    let l = self.adts[id.ix()].layout;
                    let (mut s, mut a) =
                        seq(self.field_order(*id, fs).into_iter().map(|(_, t)| {
                            let (s, a) = self.layout(t);
                            (s, if l.packed { 1 } else { a })
                        }));
                    a = a.max(u64::from(l.align.unwrap_or(1)));
                    s = up(s, a);
                    (s, a)
                }
                AdtKind::Choice(vs) => {
                    if self.is_bare(*id) {
                        let n = u64::from(self.tag_int(*id).0.bits() / 8);
                        return (n, n);
                    }
                    let n = tag_bytes(vs.len());
                    let parts = vs.iter().map(|v| {
                        let ts: Vec<TyId> = v.fields.iter().map(|f| f.ty).collect();
                        self.stored(&ts)
                    });
                    seq([(n, n), union(parts)])
                }
            },
        }
    }
}
