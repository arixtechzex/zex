//! C types. Equal types share one table entry, so a type that keeps being built
//! from itself takes no more space than its source text.

use std::collections::HashMap;

use crate::limits;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TyId(pub u32);
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TagId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Num {
    Char,
    SChar,
    UChar,
    Short,
    UShort,
    Int,
    UInt,
    Long,
    ULong,
    LongLong,
    ULongLong,
    Float,
    Double,
}

impl Num {
    pub const ALL: [Num; 13] = [
        Num::Char,
        Num::SChar,
        Num::UChar,
        Num::Short,
        Num::UShort,
        Num::Int,
        Num::UInt,
        Num::Long,
        Num::ULong,
        Num::LongLong,
        Num::ULongLong,
        Num::Float,
        Num::Double,
    ];

    /// Name in C, name in `std.c`, and size on every machine Zex supports. We have the
    /// C compiler confirm the size.
    pub fn info(self) -> (&'static str, &'static str, u32) {
        match self {
            Num::Char => ("char", "c_char", 1),
            Num::SChar => ("signed char", "c_schar", 1),
            Num::UChar => ("unsigned char", "c_uchar", 1),
            Num::Short => ("short", "c_short", 2),
            Num::UShort => ("unsigned short", "c_ushort", 2),
            Num::Int => ("int", "c_int", 4),
            Num::UInt => ("unsigned int", "c_uint", 4),
            Num::Long => ("long", "c_long", 8),
            Num::ULong => ("unsigned long", "c_ulong", 8),
            Num::LongLong => ("long long", "c_longlong", 8),
            Num::ULongLong => ("unsigned long long", "c_ulonglong", 8),
            Num::Float => ("float", "c_float", 4),
            Num::Double => ("double", "c_double", 8),
        }
    }

    /// Whether the integer `v` fits this type.
    pub fn fits(self, v: i128) -> bool {
        let bits = self.info().2 * 8;
        match self.sign() {
            Some(true) => v >= -(1 << (bits - 1)) && v < 1 << (bits - 1),
            Some(false) => v >= 0 && v < 1 << bits,
            // `char` is signed on some machines and unsigned on others.
            None => (0..128).contains(&v) && self == Num::Char,
        }
    }

    /// Whether it's a signed or an unsigned integer. `char` is neither, since that
    /// depends on the machine.
    pub fn sign(self) -> Option<bool> {
        Some(match self {
            Num::SChar | Num::Short | Num::Int | Num::Long | Num::LongLong => true,
            Num::UChar | Num::UShort | Num::UInt | Num::ULong | Num::ULongLong => false,
            Num::Char | Num::Float | Num::Double => return None,
        })
    }
}

/// C names for integers of a known size, with their Zex types.
const FIXED: &[(&str, &str, bool, u32)] = &[
    ("int8_t", "i8", true, 1),
    ("int16_t", "i16", true, 2),
    ("int32_t", "i32", true, 4),
    ("int64_t", "i64", true, 8),
    ("uint8_t", "u8", false, 1),
    ("uint16_t", "u16", false, 2),
    ("uint32_t", "u32", false, 4),
    ("uint64_t", "u64", false, 8),
    ("size_t", "usize", false, 8),
    ("ssize_t", "isize", true, 8),
    ("ptrdiff_t", "isize", true, 8),
    ("intptr_t", "isize", true, 8),
    ("uintptr_t", "usize", false, 8),
];

pub const CONST: u8 = 1;
pub const VOLATILE: u8 = 2;
pub const RESTRICT: u8 = 4;
/// Set on a pointer's function type if the function doesn't return. For gcc
/// that's part of the type.
pub const NORETURN: u8 = 8;

/// A type and its qualifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Q {
    pub ty: TyId,
    pub quals: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Ty {
    Void,
    Bool,
    Num(Num),
    /// An integer of fixed size: its Zex type and the C type behind the name.
    Fixed(&'static str, Num),
    Ptr(Q),
    /// `None` for `[]` or a length we couldn't evaluate.
    Array(Q, Option<u64>),
    Fn {
        ret: Q,
        params: Vec<Q>,
        variadic: bool,
    },
    Tag(TagId),
    /// A type that Zex has no equivalent for, and why.
    Bad(String),
    /// A pointer to such a type.
    BadPtr(String),
}

pub struct Types {
    list: Vec<Ty>,
    /// Nesting depth of each type, and number of names in it when written out.
    size: Vec<(u16, u32)>,
    ids: HashMap<Ty, TyId>,
}

impl Types {
    pub fn new() -> Types {
        Types {
            list: Vec::new(),
            size: Vec::new(),
            ids: HashMap::new(),
        }
    }

    pub fn get(&self, t: TyId) -> &Ty {
        &self.list[t.0 as usize]
    }

    pub fn full(&self) -> bool {
        self.list.len() > limits::TYPES
    }

    pub fn bad(&mut self, why: impl Into<String>) -> TyId {
        self.add(Ty::Bad(why.into()))
    }

    pub fn add(&mut self, t: Ty) -> TyId {
        if let Some(id) = self.ids.get(&t) {
            return *id;
        }
        let parts: Vec<TyId> = match &t {
            Ty::Ptr(q) | Ty::Array(q, _) => vec![q.ty],
            Ty::Fn { ret, params, .. } => {
                let ps = params.iter().map(|p| p.ty);
                std::iter::once(ret.ty).chain(ps).collect()
            }
            _ => Vec::new(),
        };
        // If a part has no equivalent then neither does the whole, but we still know
        // that a pointer is one.
        for p in &parts {
            match (self.get(*p), &t) {
                (Ty::Bad(why), Ty::Ptr(_)) => return self.add(Ty::BadPtr(why.clone())),
                (Ty::BadPtr(_), Ty::Ptr(_)) | (Ty::Bad(_), _) => return *p,
                (Ty::BadPtr(why), _) => return self.add(Ty::Bad(why.clone())),
                _ => {}
            }
        }
        let (mut depth, mut weight) = (0u16, 1u32);
        for p in parts {
            let (d, w) = self.size[p.0 as usize];
            depth = depth.max(d + 1);
            weight = weight.saturating_add(w);
        }
        if depth > limits::DEPTH || weight > limits::WEIGHT {
            let why = "its type is too large".to_string();
            return self.add(match t {
                Ty::Ptr(_) => Ty::BadPtr(why),
                _ => Ty::Bad(why),
            });
        }
        let id = TyId(self.list.len() as u32);
        self.list.push(t.clone());
        self.size.push((depth, weight));
        self.ids.insert(t, id);
        id
    }

    /// What the typedef `name` for `t` stands for.
    pub fn named(&mut self, name: &str, t: Q) -> Q {
        let n = match self.get(t.ty) {
            Ty::Num(n) | Ty::Fixed(_, n) => *n,
            _ => return t,
        };
        let same = |x: &&(&str, &str, bool, u32)| {
            x.0 == name && n.sign() == Some(x.2) && n.info().2 == x.3
        };
        match FIXED.iter().find(same) {
            Some(x) => Q {
                ty: self.add(Ty::Fixed(x.1, n)),
                quals: t.quals,
            },
            None => t,
        }
    }
}
