//! The ZIR data structures.
//!
//! A [`Module`] holds monomorphic types, interfaces with their vtables, globals
//! and functions. A function is a graph of basic blocks over typed locals, each
//! block ending in a single terminator. Everything the language does implicitly
//! is explicit here: drops, drop flags, checks for overflow, indexes and
//! `where`, wrapping into `T?`/`T!`, `defer`, reference counting, and the boxing
//! of recursive fields.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use zex_syntax::limits::{self, work};
use zex_syntax::Span;

pub use zex_check::program::Layout;
pub use zex_check::types::IntK;

macro_rules! id {
    ($name:ident, $prefix:literal) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(pub u32);
        impl $name {
            pub fn ix(self) -> usize {
                self.0 as usize
            }
        }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, concat!($prefix, "{}"), self.0)
            }
        }
    };
}

id!(TyId, "t");
id!(AdtId, "adt");
id!(IfaceId, "iface");
id!(VtableId, "vt");
id!(FuncId, "fn");
id!(GlobalId, "g");
id!(CFuncId, "c");
id!(LocalId, "_");
id!(BlockId, "bb");

/// How a sequence item or lent value is passed to the body (spec §18).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ItemMode {
    Read,
    Mut,
    Own,
}

/// A monomorphic type.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Ty {
    Void,
    Never,
    Bool,
    Char,
    Int(IntK),
    F32,
    F64,
    Str,
    Bytes,
    Duration,
    Size,
    Tuple(Vec<TyId>),
    /// An instance of a record or choice
    Adt(AdtId),
    /// `T?`: variant 0 is `none`, variant 1 is `some` with one field
    Opt(TyId),
    /// `T ! E`: variant 0 is `ok`, variant 1 is `err`, with one field each
    Res(TyId, TyId),
    List(TyId),
    Map(TyId, TyId),
    Set(TyId),
    /// `{lo, hi, inclusive}`.
    Range(TyId),
    Array(TyId, u64),
    /// Pointer to a block `{strong, weak, T}`
    Shared(TyId),
    Weak(TyId),
    Cell(TyId),
    /// A borrow, `&T` or `&mut T`. Never owns anything.
    Ptr(TyId, bool),
    /// `*T`, a raw pointer (spec §22.2). Freely copyable, may be null.
    Raw(TyId),
    /// Owning pointer to a heap value, for recursive fields and `dyn` data
    Box(TyId),
    /// A function value `{code, env, drop_env}`, with its parameters as passed and its
    /// result. Dropping it drops the environment if it's owned (`own fn`).
    Fn(Vec<TyId>, TyId),
    /// A bare code pointer, for callbacks and thunks
    FnPtr(Vec<TyId>, TyId),
    /// `extern fn`, a pointer to a C function. Parameters are
    /// passed by value.
    CFn(Vec<TyId>, TyId),
    /// An interface value: the fat pointer `{data: box, vtable}`
    Dyn(IfaceId),
    /// `Seq<T>`: `{code, env}`, like a borrowing function value of type
    /// `fn(fn(item) -> i32) -> i32`. Owns nothing; the environment lives in the
    /// frame that created it.
    Seq(TyId, ItemMode),
}

#[derive(Clone, Debug)]
pub struct FieldDef {
    pub name: String,
    pub ty: TyId,
}

#[derive(Clone, Debug)]
pub struct VariantDef {
    pub name: String,
    /// Integer value of the tag (`Kind.to_int`).
    pub value: i128,
    pub fields: Vec<FieldDef>,
}

#[derive(Clone, Debug)]
pub enum AdtKind {
    Record(Vec<FieldDef>),
    Choice(Vec<VariantDef>),
}

#[derive(Clone, Debug)]
pub struct AdtDef {
    /// Display name including type arguments, e.g. `Pair<int, str>`.
    pub name: String,
    pub kind: AdtKind,
    /// From `@repr`, `@packed` and `@align` (spec §25.1).
    pub layout: Layout,
    /// The user's `drop` method (spec §17), which runs before the fields are dropped.
    pub user_drop: Option<FuncId>,
    /// The type has its own `clone` (spec §8), which every copy goes through. Its
    /// values therefore have an owner, just as with `drop`.
    pub own_clone: bool,
    /// Declared in `lib/`.
    pub lib: bool,
    /// It's a `view type` (spec §19), so it may contain other views (`views.rs`).
    pub view: bool,
}

#[derive(Clone, Debug)]
pub struct IfaceMethod {
    pub name: String,
    /// Parameters as passed, not counting the receiver.
    pub params: Vec<TyId>,
    pub ret: TyId,
    /// How the receiver is passed. `Read` and `Mut` are pointers to the data. With
    /// `Own` it's the interface value itself, which the method destroys.
    pub recv: ItemMode,
    /// Not a method but an upcast: returns the same data as a value of an interface
    /// that this one extends. Takes the value or a pointer to it, and accordingly the
    /// result owns or borrows the data.
    pub up: bool,
}

#[derive(Clone, Debug)]
pub struct IfaceDef {
    pub name: String,
    pub methods: Vec<IfaceMethod>,
}

/// The method table for a concrete type and an interface.
#[derive(Clone, Debug)]
pub struct Vtable {
    pub iface: IfaceId,
    pub ty: TyId,
    /// Shims in the order of `IfaceDef::methods`. Each takes the data as `&T`/`&mut T`,
    /// followed by the method's other parameters.
    pub methods: Vec<FuncId>,
    /// Destroys the data and frees its block.
    pub free: FuncId,
    /// The data contains a view, and the program moves interface values to other
    /// memory. Such a value only ever borrows: it has no function to move it
    /// (`L::move_glue`) and is never made from a box.
    pub lent: bool,
}

/// Runtime functions that start something concurrent.
const STARTS: [&str; 2] = ["zx_thread_start", TASK_START];
const TASK_START: &str = "zx_task_start";

/// Runtime functions that wait. A task that's being cancelled, or has run out of
/// time, leaves from inside of them as if they had panicked.
pub(crate) const LEAVES: [&str; 12] = [
    "zx_io_listen",
    "zx_io_connect",
    "zx_io_accept",
    "zx_io_read",
    "zx_io_write",
    "zx_read",
    "zx_read_stdin",
    "zx_read_line",
    "zx_os_lock",
    "zx_os_wait",
    "zx_os_ready",
    "zx_os_write_pipe",
];

#[derive(Clone, Debug)]
pub struct Global {
    pub name: String,
    pub ty: TyId,
    /// `static var`: its value can be moved out and replaced.
    pub mutable: bool,
    /// Every thread has its own copy.
    pub per_thread: bool,
    /// From `@lang("ctx.<field>")` in `lib/`: one per task and per thread. In a
    /// single-threaded program it's an ordinary variable.
    pub ctx: Option<String>,
    /// `@align(n)`.
    pub align: Option<u32>,
    /// The initial value. If `None`, `static$init` stores one.
    pub data: Option<Data>,
    /// Declared in `lib/`.
    pub lib: bool,
}

/// A value stored in the program file.
#[derive(Clone, Debug, PartialEq)]
pub enum Data {
    One(Const),
    /// The elements of a fixed array
    Many(Vec<Data>),
    /// A fixed array with the same value everywhere
    Repeat(Box<Data>),
    /// The parts of a record, tuple, range or empty collection
    Fields(Vec<Data>),
    /// A variant and its fields.
    Variant(u32, Vec<Data>),
    Opt(Option<Box<Data>>),
    /// A raw pointer to this address
    Addr(u64),
}

impl Data {
    /// Whether the value consists of zero bytes only.
    pub fn is_zero(&self) -> bool {
        match self {
            Data::One(Const::Int(0, _) | Const::Bool(false) | Const::Char('\0')) => true,
            Data::One(Const::Float(x, _)) => x.to_bits() == 0,
            Data::One(Const::Duration(0) | Const::Size(0)) => true,
            Data::Addr(0) | Data::Opt(None) => true,
            Data::Many(ds) | Data::Fields(ds) => ds.iter().all(Data::is_zero),
            Data::Repeat(d) => d.is_zero(),
            Data::One(_) | Data::Variant(..) | Data::Opt(Some(_)) | Data::Addr(_) => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalKind {
    /// `_0`, the return value
    Ret,
    /// Owns its value, which is dropped or moved exactly once on every path
    Owner,
    /// Never dropped: borrows, plain copies, and parameters passed by borrow
    Plain,
    /// A drop flag
    Flag,
}

#[derive(Clone, Debug)]
pub struct LocalDecl {
    pub ty: TyId,
    pub kind: LocalKind,
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Proj {
    /// Field of a record or tuple, or of the current variant after `Variant`
    Field(u32),
    /// View the value as variant `n` of a choice, `T?` or `T!`
    Variant(u32),
    /// Element at `local`, an `int` already checked against the length
    Index(LocalId),
    /// Element at a constant index (arrays, and tuples of known shape)
    ConstIndex(u64),
    /// Through a `&T`, `&mut T`, `*T`, `box T`, `shared T` or `Cell<T>`
    Deref,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Root {
    Local(LocalId),
    Global(GlobalId),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Place {
    pub root: Root,
    pub proj: Vec<Proj>,
}

impl Place {
    pub fn local(l: LocalId) -> Place {
        Place {
            root: Root::Local(l),
            proj: Vec::new(),
        }
    }
    pub fn with(&self, p: Proj) -> Place {
        let mut q = self.clone();
        q.proj.push(p);
        q
    }
    pub fn field(&self, i: u32) -> Place {
        self.with(Proj::Field(i))
    }
    pub fn deref(&self) -> Place {
        self.with(Proj::Deref)
    }
    pub fn as_local(&self) -> Option<LocalId> {
        match self.root {
            Root::Local(l) if self.proj.is_empty() => Some(l),
            _ => None,
        }
    }
    pub fn root_local(&self) -> Option<LocalId> {
        match self.root {
            Root::Local(l) => Some(l),
            Root::Global(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Const {
    Void,
    Bool(bool),
    Char(char),
    Int(i128, IntK),
    Float(f64, bool),
    Str(String),
    Bytes(Vec<u8>),
    /// In nanoseconds
    Duration(i64),
    /// In bytes
    Size(i64),
    /// Code of a function, as a `FnPtr`
    Func(FuncId),
    /// Address of a C function, as a `CFn`
    CFunc(CFuncId),
    /// Address of a NUL-terminated string, as a `Raw`
    CStr(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Operand {
    /// Bitwise copy. If the type needs dropping, only into a `Plain` local.
    Copy(Place),
    /// Transfers ownership, leaving the place uninitialized
    Move(Place),
    Const(Const, TyId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl BinOp {
    pub fn name(self) -> &'static str {
        match self {
            BinOp::Add => "add",
            BinOp::Sub => "sub",
            BinOp::Mul => "mul",
            BinOp::Div => "div",
            BinOp::Rem => "rem",
            BinOp::BitAnd => "and",
            BinOp::BitOr => "or",
            BinOp::BitXor => "xor",
            BinOp::Shl => "shl",
            BinOp::Shr => "shr",
            BinOp::Eq => "eq",
            BinOp::Ne => "ne",
            BinOp::Lt => "lt",
            BinOp::Le => "le",
            BinOp::Gt => "gt",
            BinOp::Ge => "ge",
        }
    }
    pub fn is_cmp(self) -> bool {
        matches!(
            self,
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
    BitNot,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AggKind {
    Tuple,
    /// A record, or variant `n` of a choice
    Adt(AdtId, Option<u32>),
    /// `none` (no operands) or `some(x)`, of type `T?`
    Opt,
    /// `ok(x)` (false) or `err(e)` (true), of type `T!`
    Res(bool),
    Range,
    Array,
    /// A library collection, built from its fields
    Coll,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Rvalue {
    Use(Operand),
    /// Copies a value and increments its reference counts: `str`, `bytes`, `shared`,
    /// `weak`, and anything containing them
    Retain(Place),
    /// `&place` or `&mut place`
    Ref(Place, bool),
    /// Can't overflow: floats, bitwise operations, comparisons of scalars
    BinOp(BinOp, Operand, Operand),
    /// Integer `+ - *`. Yields a pair `(T, bool)`, with the flag set on overflow
    CheckedBinOp(BinOp, Operand, Operand),
    UnOp(UnOp, Operand),
    /// A numeric conversion that can't fail; checks come before it, explicitly
    Cast(Operand, TyId),
    Aggregate(AggKind, Vec<Operand>),
    /// Variant index of a choice, `T?` or `T!`
    Discriminant(Place),
    /// Length of a list, array, string (in bytes), map or set
    Len(Place),
    /// Moves a value into a memory block, turning it into a box. The block
    /// is the first operand and comes from `block.new`: nothing in ZIR
    /// allocates except calls.
    BoxNew(Operand, Operand),
    /// Makes an interface value from a boxed concrete value
    MakeDyn(Operand, VtableId),
    /// Whether an interface value contains the type of this vtable
    DynIs(Place, VtableId),
    /// Address of the data in an interface value that's known to contain the
    /// type of this vtable
    DynData(Place, VtableId),
    /// A function value from code (a `FnPtr` that takes `&Env` first) and environment
    /// (`&Env` borrowed from the frame, or `box Env` if `own`). Named functions don't
    /// use theirs, so it's an empty string in the program file.
    MakeFn(Operand, Operand, bool),
    /// Same for a `shared T`: the counts (both 1) and the value
    SharedNew(Operand, Operand),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stmt {
    Assign(Place, Rvalue),
    /// Ends an owner whose parts have all been moved or dropped individually (`match
    /// own`). Doesn't run any drop.
    Forget(LocalId),
    /// Marks a local as initialized, after outlined code in a body function has stored
    /// its value through a pointer.
    Init(LocalId),
    /// No effect. The code that follows belongs to this line of this file
    /// in `Module::files`.
    Line(u32, u32),
    /// Start or end of the code of a `defer` (`tidy`). Never on a cleanup path, and
    /// removed before `elab`.
    Tidy(bool),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Callee {
    Func(FuncId),
    /// A C function. Takes all arguments by value and never panics.
    C(CFuncId),
    /// Calls an `extern fn` value, passed as the first argument
    CValue,
    /// A runtime operation, named `Type.method`
    Intrinsic(String, Vec<TyId>),
    /// Calls a function value (`Fn` or `Seq`), passed as the first argument
    Value,
    /// Same, but we know which function it is: a closure
    /// literal or a thunk
    Known(FuncId),
    /// A method of an interface value; the first argument is `&dyn` or `&mut dyn`
    Virtual(IfaceId, u32),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Terminator {
    Goto(BlockId),
    /// `cond` is a `bool` operand
    Branch(Operand, BlockId, BlockId),
    /// Jumps depending on an integer: `(value, target)` cases, then the default
    Switch(Operand, Vec<(i128, BlockId)>, BlockId),
    Call {
        callee: Callee,
        args: Vec<Operand>,
        dest: Place,
        /// `None` if the call doesn't return (type `never`)
        target: Option<BlockId>,
        /// Where cleanup continues if the call panics, or `None` if this frame has
        /// nothing to clean up
        unwind: Option<BlockId>,
    },
    /// Drops the value at `place`: user `drop` first, then the parts. If there's a
    /// flag, only when it's true, and the flag is cleared first so that a panic during
    /// the drop won't see the value again.
    Drop {
        place: Place,
        flag: Option<LocalId>,
        target: BlockId,
        unwind: Option<BlockId>,
    },
    Return,
    /// Starts a panic with a `str` message and a source location
    Panic {
        msg: Operand,
        loc: String,
        /// `lib/` claims this can't happen (`@no_overflow`). Debug
        /// builds check anyway.
        never: bool,
        unwind: Option<BlockId>,
    },
    /// Ends a cleanup block; unwinding continues in the caller
    Resume,
    Unreachable,
}

impl Rvalue {
    pub fn operands_mut(&mut self) -> Vec<&mut Operand> {
        match self {
            Rvalue::Use(o) | Rvalue::UnOp(_, o) | Rvalue::Cast(o, _) | Rvalue::MakeDyn(o, _) => {
                vec![o]
            }
            Rvalue::BinOp(_, a, b)
            | Rvalue::CheckedBinOp(_, a, b)
            | Rvalue::MakeFn(a, b, _)
            | Rvalue::BoxNew(a, b)
            | Rvalue::SharedNew(a, b) => vec![a, b],
            Rvalue::Aggregate(_, os) => os.iter_mut().collect(),
            Rvalue::Retain(_)
            | Rvalue::Ref(..)
            | Rvalue::Discriminant(_)
            | Rvalue::Len(_)
            | Rvalue::DynIs(..)
            | Rvalue::DynData(..) => Vec::new(),
        }
    }
}

impl Terminator {
    pub fn operands_mut(&mut self) -> Vec<&mut Operand> {
        match self {
            Terminator::Branch(o, ..) | Terminator::Switch(o, ..) => vec![o],
            Terminator::Call { args, .. } => args.iter_mut().collect(),
            Terminator::Panic { msg, .. } => vec![msg],
            _ => Vec::new(),
        }
    }

    pub fn successors(&self) -> Vec<BlockId> {
        match self {
            Terminator::Goto(b) => vec![*b],
            Terminator::Branch(_, a, b) => vec![*a, *b],
            Terminator::Switch(_, cs, d) => {
                let mut v: Vec<BlockId> = cs.iter().map(|c| c.1).collect();
                v.push(*d);
                v
            }
            Terminator::Call { target, unwind, .. } => {
                target.iter().chain(unwind).copied().collect()
            }
            Terminator::Drop { target, unwind, .. } => {
                std::iter::once(*target).chain(*unwind).collect()
            }
            Terminator::Panic { unwind, .. } => unwind.iter().copied().collect(),
            Terminator::Return | Terminator::Resume | Terminator::Unreachable => Vec::new(),
        }
    }
    pub fn successors_mut(&mut self) -> Vec<&mut BlockId> {
        match self {
            Terminator::Goto(b) => vec![b],
            Terminator::Branch(_, a, b) => vec![a, b],
            Terminator::Switch(_, cs, d) => {
                let mut v: Vec<&mut BlockId> = cs.iter_mut().map(|c| &mut c.1).collect();
                v.push(d);
                v
            }
            Terminator::Call { target, unwind, .. } => {
                target.iter_mut().chain(unwind.iter_mut()).collect()
            }
            Terminator::Drop { target, unwind, .. } => {
                std::iter::once(target).chain(unwind.iter_mut()).collect()
            }
            Terminator::Panic { unwind, .. } => unwind.iter_mut().collect(),
            Terminator::Return | Terminator::Resume | Terminator::Unreachable => Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub term: Terminator,
    /// Part of a cleanup path, i.e. runs during unwinding.
    pub cleanup: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FuncKind {
    /// A function or method from user code
    User,
    /// A `test` block.
    Test,
    /// Body of a closure literal; parameter 1 is the environment
    Closure,
    /// A loop body, `with` body or the rest of a statement, called by a generator or
    /// lending function (spec §18). Parameter 1 is the environment and parameter 2 the
    /// item. Returns an exit code, where 0 means continue.
    Body,
    /// A generator or lending function, lowered to take the continuation as its last parameter
    Generator,
    /// Compiler-generated: drop glue, `to_str`, `eq`, shims, thunks
    Glue,
}

#[derive(Clone, Debug)]
pub struct Func {
    pub name: String,
    pub kind: FuncKind,
    /// Locals `_1 ..= _n` are the parameters, in order.
    pub params: usize,
    pub locals: Vec<LocalDecl>,
    pub blocks: Vec<Block>,
    /// Source location of the declaration, as `file:line:col`.
    pub loc: String,
    /// Comes from the library, according to the flag that the loader set on its module.
    /// Not set for compiler-generated code.
    pub lib: bool,
    /// From here on, whatever the returned pointer points to can only be reached
    /// through that pointer (`@fresh`, `lib/` only).
    pub fresh: bool,
    /// The result depends only on the arguments and on memory, and the call has no
    /// effects, so calling it twice in a row gives the same result (`@pure`, `lib/`
    /// only, and only if the first type argument is a string).
    pub pure: bool,
    /// Body of a lending call in a `defer` that runs after a panic. Another panic in
    /// here ends the program, so there's nothing to clean up.
    pub cleaning: bool,
    /// The closure of a task in a `group`, or the `lib/` function that hands it to the
    /// group. Even though such a closure owns its environment, it may hold borrows,
    /// because the group keeps them until all its tasks are done.
    pub grouped: bool,
    /// Hint for the C compiler.
    pub hint: Hint,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hint {
    None,
    /// `@inline`
    Inline,
    /// `@noinline`
    Noinline,
    /// `@cold`, which also prevents inlining
    Cold,
}

impl Func {
    /// Whether there are at most `n` statements and blocks.
    pub fn at_most(&self, n: usize) -> bool {
        let mut sum = 0;
        self.blocks.iter().all(|b| {
            sum += b.stmts.len() + 1;
            sum <= n
        })
    }
    /// Rough size, for the work budget.
    pub fn weight(&self) -> usize {
        let stmts: usize = self.blocks.iter().map(|b| b.stmts.len()).sum();
        1 + (self.locals.len() + stmts) / 4 + self.blocks.len()
    }
    /// Whether the function comes from the library in `lib/`. This is the only place in
    /// ZIR that decides that.
    pub fn is_lib(&self) -> bool {
        self.lib
    }

    pub fn ret_ty(&self) -> TyId {
        self.locals[0].ty
    }
}

/// A function as C sees it (spec §23): either an external one, or the one through
/// which C calls `body`.
#[derive(Clone, Debug, PartialEq)]
pub struct CFunc {
    /// Linker symbol, if it has one.
    pub link: Option<String>,
    pub name: String,
    pub params: Vec<TyId>,
    /// Whether it takes further arguments (`...`).
    pub variadic: bool,
    pub ret: TyId,
    pub body: Option<FuncId>,
    /// Declared only in `lib/`.
    pub lib: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum GlueKind {
    Drop,
    /// Drops the parts of a choice, after the user's `drop`
    Parts,
    /// Drops a value that has its own block, and frees the block: what's behind a
    /// `box`, an interface value or an `own` closure
    Free,
    ToStr,
    Eq,
    Cmp,
    Hash,
    Clone,
    /// Moves what the value owns into the memory of a given allocator (spec §21.3)
    Rehome,
    /// Same for a value that has its own block, including the block
    Move,
}

#[derive(Clone, Debug)]
pub struct TestEntry {
    pub name: String,
    pub module: String,
    pub func: FuncId,
    /// Runs `func`, reports its error if there is one, and returns 0 or 1.
    pub start: FuncId,
    /// Source location of its name.
    pub loc: String,
    pub skip: Option<String>,
}

#[derive(Default)]
pub struct Module {
    pub tys: Vec<Ty>,
    pub ty_map: HashMap<Ty, TyId>,
    pub adts: Vec<AdtDef>,
    pub ifaces: Vec<IfaceDef>,
    pub vtables: Vec<Vtable>,
    pub globals: Vec<Global>,
    pub cfuncs: Vec<CFunc>,
    /// Libraries named with `@link`.
    pub links: Vec<String>,
    pub funcs: Vec<Func>,
    pub glue: HashMap<(TyId, GlueKind), FuncId>,
    /// Fields of the collections, which `lib/` declares as records.
    pub colls: HashMap<TyId, Vec<FieldDef>>,
    pub main: Option<FuncId>,
    /// Runs a `main` that can fail, prints its error and returns the exit code.
    pub start: Option<FuncId>,
    /// Initializes the statics. Runs before `main` and before the tests.
    pub init: Option<FuncId>,
    /// Runs after each test and moves what the statics own into the
    /// process's memory.
    pub keep: Option<FuncId>,
    pub tests: Vec<TestEntry>,
    /// The source files that `Stmt::Line` refers to.
    pub files: Vec<String>,
    /// Which of them are library modules.
    pub lib_files: HashSet<u32>,
    /// Functions that never panic, as determined by `elab`.
    pub quiet: HashSet<FuncId>,
    /// Functions in `lib/` that run the function values they're given in
    /// another task or thread.
    pub sends: HashSet<FuncId>,
    /// Whether anything can be ended early from outside: a task, or a call with a time limit.
    pub limits: bool,
    /// Where each function is declared, or what caused it to exist.
    pub spans: Vec<Span>,
    /// Size of the source in bytes.
    pub bytes: u64,
    /// Cached facts about types.
    pub known: Known,
}

/// Facts about types. Invalidated when a type gets its fields.
#[derive(Default, Debug)]
pub struct Known {
    pub layout: RefCell<HashMap<TyId, crate::layout::Size>>,
    cell: RefCell<HashMap<TyId, bool>>,
    drop: RefCell<HashMap<TyId, bool>>,
    code: RefCell<HashMap<TyId, bool>>,
    by_mut: RefCell<HashMap<TyId, bool>>,
    empty: RefCell<HashMap<TyId, bool>>,
    /// Current nesting of layout computations (`Module::layout`).
    pub depth: std::cell::Cell<u32>,
}

impl Known {
    pub fn forget(&mut self) {
        *self = Known::default();
    }
}

impl Module {
    /// Sets the function that the following messages are about.
    pub fn at(&self, f: usize) {
        limits::at(self.spans.get(f).copied().unwrap_or_default());
    }

    pub fn intern(&mut self, t: Ty) -> TyId {
        if let Some(&id) = self.ty_map.get(&t) {
            return id;
        }
        let id = TyId(self.tys.len() as u32);
        self.tys.push(t.clone());
        self.ty_map.insert(t, id);
        id
    }
    pub fn ty(&self, t: TyId) -> &Ty {
        work(1, &limits::LOWER);
        &self.tys[t.ix()]
    }
    pub fn func(&self, f: FuncId) -> &Func {
        &self.funcs[f.ix()]
    }

    /// Whether the program is single-threaded: it starts no threads, and C can't call
    /// in from another one because the program never hands it a function.
    pub fn one_thread(&self) -> bool {
        !self.has_contexts() && !self.c_enters()
    }

    /// Whether the program hands C a function it can call. That can happen on any
    /// thread, including ones we know nothing about.
    pub fn c_enters(&self) -> bool {
        self.cfuncs.iter().any(|c| c.body.is_some() && !c.lib)
    }

    /// Whether the program starts threads or tasks, i.e. reaches a runtime function
    /// that creates one. Per-task state then lives in the running context
    /// (`runtime/zex_ctx.h`) and not in process-wide variables.
    pub fn has_contexts(&self) -> bool {
        self.cfuncs
            .iter()
            .any(|c| c.lib && c.body.is_none() && STARTS.contains(&c.name.as_str()))
    }

    /// Whether the program starts tasks, and not just threads.
    pub fn has_tasks(&self) -> bool {
        self.cfuncs
            .iter()
            .any(|c| c.body.is_none() && c.name == TASK_START)
    }

    /// Whether anything can be ended early from outside: a task, or a call with a time limit.
    pub fn limits(&self) -> bool {
        self.has_contexts()
            || self.funcs.iter().flat_map(|f| &f.blocks).any(|b| {
                matches!(&b.term, Terminator::Call { callee: Callee::Intrinsic(n, _), .. }
                    if n == "task.limited")
            })
    }

    /// Whether a value of the type has an owner. That's the case if dropping it does
    /// something, if copying it calls a user-defined `clone`, or if it contains a
    /// `Cell`. A `Cell` has to stay in one place because everyone borrowing it must
    /// see the same contents.
    pub fn needs_drop(&self, t: TyId) -> bool {
        if let Some(&x) = self.known.drop.borrow().get(&t) {
            return x;
        }
        let x = self.needs_drop_in(t, &mut HashSet::new());
        self.known.drop.borrow_mut().insert(t, x);
        x
    }

    fn needs_drop_in(&self, t: TyId, seen: &mut HashSet<TyId>) -> bool {
        match self.ty(t) {
            Ty::Str
            | Ty::Bytes
            | Ty::List(_)
            | Ty::Map(..)
            | Ty::Set(_)
            | Ty::Shared(_)
            | Ty::Weak(_)
            | Ty::Box(_)
            | Ty::Dyn(_)
            | Ty::Cell(_)
            | Ty::Fn(..) => true,
            Ty::Tuple(ts) => ts.clone().iter().any(|&x| self.needs_drop_in(x, seen)),
            Ty::Opt(a) | Ty::Range(a) | Ty::Array(a, _) => self.needs_drop_in(*a, seen),
            Ty::Res(a, b) => self.needs_drop_in(*a, seen) || self.needs_drop_in(*b, seen),
            Ty::Adt(a) => {
                if !seen.insert(t) {
                    return false;
                }
                let d = &self.adts[a.ix()];
                if d.user_drop.is_some() || d.own_clone {
                    return true;
                }
                let fields: Vec<TyId> = match &d.kind {
                    AdtKind::Record(fs) => fs.iter().map(|f| f.ty).collect(),
                    AdtKind::Choice(vs) => vs
                        .iter()
                        .flat_map(|v| v.fields.iter().map(|f| f.ty))
                        .collect(),
                };
                fields.into_iter().any(|x| self.needs_drop_in(x, seen))
            }
            // Borrows own nothing. Neither do raw pointers, which are
            // freely copyable: a library type that owns memory
            // through one has its own `drop`. A `Seq` lives in the
            // frame that created it.
            Ty::Ptr(..)
            | Ty::Raw(_)
            | Ty::FnPtr(..)
            | Ty::CFn(..)
            | Ty::Seq(..)
            | Ty::Void
            | Ty::Never
            | Ty::Bool
            | Ty::Char
            | Ty::Int(_)
            | Ty::F32
            | Ty::F64
            | Ty::Duration
            | Ty::Size => false,
        }
    }

    /// Whether a value of type `t` holds a `&mut`, directly or in memory it owns: a
    /// view with a `mut` field, a tuple or `T?` containing one, or a closure's
    /// environment. What a handle or pointer leads to doesn't count.
    pub fn holds_mut(&self, t: TyId) -> bool {
        if let Some(&x) = self.known.by_mut.borrow().get(&t) {
            return x;
        }
        // A type can contain itself through a box. So in the end we only know the answer
        // for `t`, not for the parts we came across.
        let (mut seen, mut todo) = (HashSet::from([t]), vec![t]);
        let mut x = false;
        while let Some(t) = todo.pop() {
            let parts: Vec<TyId> = match self.ty(t) {
                Ty::Ptr(_, true) => {
                    x = true;
                    break;
                }
                Ty::Tuple(ts) => ts.clone(),
                Ty::Array(a, _) | Ty::Opt(a) | Ty::Range(a) | Ty::Box(a) => vec![*a],
                Ty::List(a) | Ty::Set(a) => vec![*a],
                Ty::Res(a, b) | Ty::Map(a, b) => vec![*a, *b],
                Ty::Adt(a) => match &self.adts[a.ix()].kind {
                    AdtKind::Record(fs) => fs.iter().map(|f| f.ty).collect(),
                    AdtKind::Choice(vs) => {
                        let fs = vs.iter().flat_map(|v| &v.fields);
                        fs.map(|f| f.ty).collect()
                    }
                },
                // Can't contain a view, but if it had a `&mut` inside, it would hold it.
                Ty::Cell(a) => vec![*a],
                // These lead to something they don't own, or are plain data. For the environment
                // of a function value or `Seq`, and the data of an interface value, the type
                // doesn't tell us what's inside; whether those may be copied is decided by the
                // loans in the borrow check.
                Ty::Ptr(_, false) | Ty::Raw(_) | Ty::Shared(_) | Ty::Weak(_) => Vec::new(),
                Ty::Fn(..) | Ty::FnPtr(..) | Ty::CFn(..) | Ty::Dyn(_) | Ty::Seq(..) => Vec::new(),
                Ty::Void | Ty::Never | Ty::Bool | Ty::Char | Ty::Int(_) | Ty::F32 | Ty::F64 => {
                    Vec::new()
                }
                Ty::Str | Ty::Bytes | Ty::Duration | Ty::Size => Vec::new(),
            };
            todo.extend(parts.into_iter().filter(|&x| seen.insert(x)));
        }
        self.known.by_mut.borrow_mut().insert(t, x);
        x
    }

    /// Whether the value itself, as opposed to something it points to, can change while
    /// it's only being read, i.e. contains a `Cell`.
    pub fn holds_cell(&self, t: TyId) -> bool {
        if let Some(&x) = self.known.cell.borrow().get(&t) {
            return x;
        }
        let x = self.find_cell(t);
        self.known.cell.borrow_mut().insert(t, x);
        x
    }

    fn find_cell(&self, t: TyId) -> bool {
        match self.ty(t) {
            Ty::Cell(_) => true,
            Ty::Tuple(ts) => ts.iter().any(|t| self.holds_cell(*t)),
            Ty::Opt(a) | Ty::Range(a) | Ty::Array(a, _) => self.holds_cell(*a),
            Ty::Res(a, b) => self.holds_cell(*a) || self.holds_cell(*b),
            Ty::Adt(id) => match &self.adts[id.ix()].kind {
                AdtKind::Record(fs) => fs.iter().any(|f| self.holds_cell(f.ty)),
                AdtKind::Choice(vs) => vs
                    .iter()
                    .any(|v| v.fields.iter().any(|f| self.holds_cell(f.ty))),
            },
            // Behind a pointer, or holds nothing: not part of the value itself. What's behind
            // a pointer is examined where it's accessed.
            Ty::List(_)
            | Ty::Map(..)
            | Ty::Set(_)
            | Ty::Shared(_)
            | Ty::Weak(_)
            | Ty::Box(_)
            | Ty::Ptr(..)
            | Ty::Raw(_)
            | Ty::Fn(..)
            | Ty::FnPtr(..)
            | Ty::CFn(..)
            | Ty::Dyn(_)
            | Ty::Seq(..)
            | Ty::Void
            | Ty::Never
            | Ty::Bool
            | Ty::Char
            | Ty::Int(_)
            | Ty::F32
            | Ty::F64
            | Ty::Str
            | Ty::Bytes
            | Ty::Duration
            | Ty::Size => false,
        }
    }

    /// Whether values of the type take up no space in C.
    pub fn is_empty(&self, t: TyId) -> bool {
        if let Some(&x) = self.known.empty.borrow().get(&t) {
            return x;
        }
        let x = match self.ty(t) {
            Ty::Void | Ty::Never => true,
            Ty::Tuple(ts) => ts.iter().all(|t| self.is_empty(*t)),
            Ty::Array(a, _) => self.is_empty(*a),
            Ty::Adt(id) => match &self.adts[id.ix()].kind {
                AdtKind::Record(fs) => fs.iter().all(|f| self.is_empty(f.ty)),
                AdtKind::Choice(_) => false,
            },
            _ => false,
        };
        self.known.empty.borrow_mut().insert(t, x);
        x
    }

    /// Whether dropping a value of the type can run user code, and therefore panic.
    pub fn drop_runs_code(&self, t: TyId) -> bool {
        if let Some(&x) = self.known.code.borrow().get(&t) {
            return x;
        }
        let x = self.drop_code_in(t, &mut HashSet::new());
        self.known.code.borrow_mut().insert(t, x);
        x
    }

    fn drop_code_in(&self, t: TyId, seen: &mut HashSet<TyId>) -> bool {
        match self.ty(t) {
            Ty::Dyn(_) | Ty::Fn(..) => true,
            Ty::Tuple(ts) => ts.clone().iter().any(|&x| self.drop_code_in(x, seen)),
            Ty::Opt(a)
            | Ty::Range(a)
            | Ty::Array(a, _)
            | Ty::Cell(a)
            | Ty::List(a)
            | Ty::Set(a)
            | Ty::Shared(a)
            | Ty::Box(a) => self.drop_code_in(*a, seen),
            Ty::Res(a, b) | Ty::Map(a, b) => {
                self.drop_code_in(*a, seen) || self.drop_code_in(*b, seen)
            }
            Ty::Adt(a) => {
                if !seen.insert(t) {
                    return false;
                }
                let d = &self.adts[a.ix()];
                if d.user_drop.is_some() {
                    return true;
                }
                let fields: Vec<TyId> = match &d.kind {
                    AdtKind::Record(fs) => fs.iter().map(|f| f.ty).collect(),
                    AdtKind::Choice(vs) => vs
                        .iter()
                        .flat_map(|v| v.fields.iter().map(|f| f.ty))
                        .collect(),
                };
                fields.into_iter().any(|x| self.drop_code_in(x, seen))
            }
            // Dropping these runs no user code: a `weak` at most frees its block, and raw
            // pointers and borrows own nothing.
            Ty::Weak(_)
            | Ty::Ptr(..)
            | Ty::Raw(_)
            | Ty::FnPtr(..)
            | Ty::CFn(..)
            | Ty::Seq(..)
            | Ty::Void
            | Ty::Never
            | Ty::Bool
            | Ty::Char
            | Ty::Int(_)
            | Ty::F32
            | Ty::F64
            | Ty::Str
            | Ty::Bytes
            | Ty::Duration
            | Ty::Size => false,
        }
    }

    /// Type of a place in a function.
    pub fn place_ty(&self, f: &Func, p: &Place) -> Result<TyId, String> {
        self.place_ty_in(&f.locals, p)
    }

    /// Whether `p` is part of a `@packed` record and may be misaligned for its type.
    /// Such a part is never borrowed.
    pub fn misaligned(&self, locals: &[LocalDecl], p: &Place) -> bool {
        let mut q = Place {
            root: p.root,
            proj: Vec::new(),
        };
        let mut packed = false;
        for pr in &p.proj {
            if matches!(pr, Proj::Deref) {
                packed = false;
            } else if let Ok(t) = self.place_ty_in(locals, &q) {
                if let Ty::Adt(a) = self.ty(t) {
                    packed |= self.adts[a.ix()].layout.packed;
                }
            }
            q.proj.push(pr.clone());
        }
        packed
            && self
                .place_ty_in(locals, p)
                .is_ok_and(|t| self.layout(t).1 > 1)
    }

    /// Type of a place, given a list of locals.
    pub fn place_ty_in(&self, locals: &[LocalDecl], p: &Place) -> Result<TyId, String> {
        let mut t = match p.root {
            Root::Local(l) => match locals.get(l.ix()) {
                Some(d) => d.ty,
                None => return Err(format!("no local {l}")),
            },
            Root::Global(g) => self.globals[g.ix()].ty,
        };
        let mut variant: Option<u32> = None;
        for pr in &p.proj {
            t = match (pr, self.ty(t)) {
                (
                    Proj::Deref,
                    Ty::Ptr(a, _) | Ty::Raw(a) | Ty::Box(a) | Ty::Shared(a) | Ty::Cell(a),
                ) => *a,
                (Proj::Variant(v), Ty::Adt(_) | Ty::Opt(_) | Ty::Res(..)) => {
                    variant = Some(*v);
                    continue;
                }
                (Proj::Field(i), Ty::Tuple(ts)) => match ts.get(*i as usize) {
                    Some(x) => *x,
                    None => return Err(format!("no field {i} in {}", self.ty_name(t))),
                },
                (Proj::Field(i), Ty::Range(a)) if *i < 2 => *a,
                (Proj::Field(2), Ty::Range(_)) => self.ty_map[&Ty::Bool],
                (Proj::Field(0), Ty::Opt(a)) if variant == Some(1) => *a,
                (Proj::Field(0), Ty::Res(a, _)) if variant == Some(0) => *a,
                (Proj::Field(0), Ty::Res(_, b)) if variant == Some(1) => *b,
                (Proj::Field(i), Ty::Adt(a)) => {
                    let fs = match (&self.adts[a.ix()].kind, variant) {
                        (AdtKind::Record(fs), None) => fs,
                        (AdtKind::Choice(vs), Some(v)) => match vs.get(v as usize) {
                            Some(vd) => &vd.fields,
                            None => return Err(format!("no variant {v}")),
                        },
                        _ => {
                            return Err(format!(
                                "field of choice {} without variant",
                                self.ty_name(t)
                            ))
                        }
                    };
                    match fs.get(*i as usize) {
                        Some(fd) => fd.ty,
                        None => return Err(format!("no field {i} in {}", self.ty_name(t))),
                    }
                }
                (
                    Proj::Index(_) | Proj::ConstIndex(_),
                    Ty::Array(a, _) | Ty::List(a) | Ty::Raw(a),
                ) => *a,
                (Proj::Field(i), Ty::List(_) | Ty::Map(..) | Ty::Set(_)) => {
                    match self.colls.get(&t).and_then(|fs| fs.get(*i as usize)) {
                        Some(f) => f.ty,
                        None => return Err(format!("no field {i} in {}", self.ty_name(t))),
                    }
                }
                (pr, _) => return Err(format!("projection {pr:?} on {}", self.ty_name(t))),
            };
            variant = None;
        }
        if variant.is_some() {
            return Err("place ends with a variant projection".into());
        }
        Ok(t)
    }

    pub fn ty_name(&self, t: TyId) -> String {
        let n = |x: &TyId| self.ty_name(*x);
        let list = |ts: &[TyId]| ts.iter().map(n).collect::<Vec<_>>().join(", ");
        match self.ty(t) {
            Ty::Void => "void".into(),
            Ty::Never => "never".into(),
            Ty::Bool => "bool".into(),
            Ty::Char => "char".into(),
            Ty::Int(k) => k.name().into(),
            Ty::F32 => "f32".into(),
            Ty::F64 => "f64".into(),
            Ty::Str => "str".into(),
            Ty::Bytes => "bytes".into(),
            Ty::Duration => "Duration".into(),
            Ty::Size => "Size".into(),
            Ty::Tuple(ts) => format!("({})", list(ts)),
            Ty::Adt(a) => self.adts[a.ix()].name.clone(),
            Ty::Opt(a) => format!("{}?", n(a)),
            Ty::Res(a, b) => format!("{} ! {}", n(a), n(b)),
            Ty::List(a) => format!("List<{}>", n(a)),
            Ty::Map(a, b) => format!("Map<{}, {}>", n(a), n(b)),
            Ty::Set(a) => format!("Set<{}>", n(a)),
            Ty::Range(a) => format!("Range<{}>", n(a)),
            Ty::Array(a, k) => format!("[{}; {k}]", n(a)),
            Ty::Shared(a) => format!("shared {}", n(a)),
            Ty::Weak(a) => format!("weak {}", n(a)),
            Ty::Cell(a) => format!("Cell<{}>", n(a)),
            Ty::Ptr(a, m) => format!("&{}{}", if *m { "mut " } else { "" }, n(a)),
            Ty::Raw(a) => format!("*{}", n(a)),
            Ty::Box(a) => format!("box {}", n(a)),
            Ty::Fn(ps, r) => format!("fn({}) -> {}", list(ps), n(r)),
            Ty::FnPtr(ps, r) => format!("fnptr({}) -> {}", list(ps), n(r)),
            Ty::CFn(ps, r) => format!("extern fn({}) -> {}", list(ps), n(r)),
            Ty::Dyn(i) => format!("dyn {}", self.ifaces[i.ix()].name),
            Ty::Seq(a, m) => format!(
                "Seq<{}{}>",
                match m {
                    ItemMode::Read => "",
                    ItemMode::Mut => "mut ",
                    ItemMode::Own => "own ",
                },
                n(a)
            ),
        }
    }
}

/// Runtime operations that never panic: they don't check anything, allocate, or
/// call back into the program. They get no cleanup path, so they're safe to run
/// while a value is half taken apart.
const NO_PANIC: &[&str] = &[
    "array.len",
    "bytes.len",
    "bytes.ptr",
    "cell.end_edit",
    "cell.end_read",
    "cell.new",
    "hash.bits",
    "hash.key",
    "hash.mix",
    "int.max",
    "int.min",
    "int.saturating_add",
    "int.saturating_mul",
    "int.saturating_sub",
    "range.contains",
    "range.is_empty",
    "str.block",
    "str.eq",
    "str.len",
    "str.ptr",
    "task.free",
    "task.hold",
];

/// Positions of the arguments that a runtime operation takes ownership of. It
/// borrows the others.
pub fn takes(name: &str) -> &'static [usize] {
    match name {
        "cell.new" | "mem.transmute" | "panic.at" => &[0],
        "ptr.write_volatile" => &[1],
        _ => &[],
    }
}

/// Groups of purely arithmetic operations.
const NO_PANIC_GROUPS: &[&str] = &[
    "atomic.",
    "bits.",
    "char.",
    "count.",
    "duration.",
    "math.",
    "mem.",
    "ptr.",
    "size.",
];

pub fn no_panic(name: &str) -> bool {
    NO_PANIC.contains(&name)
        || NO_PANIC_GROUPS.iter().any(|g| name.starts_with(g))
        || (name.starts_with("float.") && name != "float.to_int")
}

impl Module {
    /// The function that drops a value of the type.
    pub fn drop_glue(&self, t: TyId) -> Option<FuncId> {
        let key = match self.ty(t) {
            Ty::Box(x) => (*x, GlueKind::Free),
            _ => (t, GlueKind::Drop),
        };
        self.glue.get(&key).copied()
    }

    /// Whether it's C code belonging to the program, as opposed to Zex or the runtime.
    pub fn foreign(&self, c: CFuncId) -> bool {
        let d = &self.cfuncs[c.ix()];
        !d.lib && d.body.is_none()
    }

    /// Whether a task can leave from inside the function (see `LEAVES`).
    pub fn leaves(&self, c: CFuncId) -> bool {
        let d = &self.cfuncs[c.ix()];
        d.lib && LEAVES.contains(&d.name.as_str())
    }

    fn drop_can_panic(&self, t: TyId) -> bool {
        match self.ty(t) {
            Ty::Str | Ty::Bytes => return false,
            Ty::Dyn(_) | Ty::Fn(..) | Ty::Seq(..) => return self.drop_runs_code(t),
            _ => {}
        }
        let glue = self.drop_glue(t);
        glue.map_or_else(|| self.drop_runs_code(t), |g| !self.quiet.contains(&g))
    }

    /// Whether executing the terminator can start or propagate a panic.
    pub fn can_panic(&self, f: &Func, t: &Terminator) -> bool {
        match t {
            Terminator::Panic { .. } => true,
            Terminator::Call {
                callee: Callee::Intrinsic(n, _),
                ..
            } => !no_panic(n),
            Terminator::Call {
                callee: Callee::C(c),
                ..
            } => self.limits && self.leaves(*c),
            Terminator::Call {
                callee: Callee::CValue,
                ..
            } => false,
            Terminator::Call {
                callee: Callee::Func(g) | Callee::Known(g),
                ..
            } => !self.quiet.contains(g),
            Terminator::Call { .. } => true,
            Terminator::Drop { place, .. } => self
                .place_ty(f, place)
                .map_or(true, |t| self.drop_can_panic(t)),
            _ => false,
        }
    }
}
