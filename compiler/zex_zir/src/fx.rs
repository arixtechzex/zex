//! Function builder: blocks, locals, scopes, clean-up paths and exits.

use std::collections::HashMap;

use zex_check::types::{Ty as CT, TyId as CTy};
use zex_syntax::ast::{Expr, NodeId};
use zex_syntax::limits::{self, work};

use crate::ir::*;
use crate::lw::{Frame, Gen, L};

/// Something a scope drops or runs when it ends, in reverse order.
#[derive(Clone, Debug)]
pub enum ItemK<'p> {
    Owner(LocalId),
    Defer(&'p Expr),
    /// A runtime call on a place, made at the end of the scope. Ends a `Cell` borrow or
    /// the iteration lock of a collection.
    Intr(&'static str, Place, TyId, Vec<TyId>),
    /// Drops part of the value that a glue function destroys.
    Drop(Place),
    /// Calls glue with the function's own argument.
    Glue(FuncId),
    /// Frees the block that the function's own argument points to, which holds a
    /// value of this type.
    Free(TyId),
    /// Sets a `bool` to false because a closure is done.
    Idle(Place),
    /// Drops the function's result if the flag says there is one. Only for the
    /// clean-up after a panic.
    Result(LocalId),
}

#[derive(Clone, Debug)]
pub struct Item<'p> {
    pub serial: u32,
    pub k: ItemK<'p>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeK {
    Block,
    Temps,
    Loop,
    Fn,
}

#[derive(Clone, Debug)]
pub struct Scope<'p> {
    pub kind: ScopeK,
    /// Owners first, then defers, so that a scope runs its defers before dropping its
    /// variables (spec §16.1).
    pub items: Items<'p>,
}

/// The items of a scope. Every list has its own id, even a copy, and records how
/// many items at its start haven't changed since the last clean-up looked at them.
/// In a long function, every call that may panic needs a clean-up. This way it
/// only has to look at what changed since the previous one, not at every item in
/// scope (`Fx::clean_up`).
#[derive(Debug)]
pub struct Items<'p> {
    v: Vec<Item<'p>>,
    id: u64,
    same: usize,
}

thread_local! {
    static LISTS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn new_list() -> u64 {
    LISTS.with(|c| {
        c.set(c.get() + 1);
        c.get()
    })
}

impl Default for Items<'_> {
    fn default() -> Self {
        Items {
            v: Vec::new(),
            id: new_list(),
            same: 0,
        }
    }
}

impl Clone for Items<'_> {
    fn clone(&self) -> Self {
        Items {
            v: self.v.clone(),
            id: new_list(),
            same: 0,
        }
    }
}

impl<'p> std::ops::Deref for Items<'p> {
    type Target = Vec<Item<'p>>;
    fn deref(&self) -> &Vec<Item<'p>> {
        &self.v
    }
}

/// We can't tell what gets changed through this, so assume all of it.
impl<'p> std::ops::DerefMut for Items<'p> {
    fn deref_mut(&mut self) -> &mut Vec<Item<'p>> {
        self.same = 0;
        &mut self.v
    }
}

impl<'p> Items<'p> {
    /// Appends an item, which leaves the earlier ones unchanged.
    pub fn push(&mut self, it: Item<'p>) {
        self.v.push(it);
    }
    pub fn insert(&mut self, at: usize, it: Item<'p>) {
        self.same = self.same.min(at);
        self.v.insert(at, it);
    }
    pub fn insert_all(&mut self, at: usize, items: Vec<Item<'p>>) {
        self.same = self.same.min(at);
        self.v.splice(at..at, items);
    }
    pub fn remove(&mut self, at: usize) -> Item<'p> {
        self.same = self.same.min(at);
        self.v.remove(at)
    }
    pub fn pop(&mut self) -> Option<Item<'p>> {
        self.same = self.same.min(self.v.len().saturating_sub(1));
        self.v.pop()
    }
    /// Number of items at the start that haven't changed since the last call.
    fn take_same(&mut self) -> usize {
        std::mem::replace(&mut self.same, usize::MAX)
    }
}

/// Result of the most recent clean-up for the items of one scope.
#[derive(Clone, Default)]
struct CleanUp {
    /// Id of the list, and the clean-up that follows its items.
    id: u64,
    prev: Option<BlockId>,
    /// Clean-up blocks of the first items, in order.
    blocks: Vec<BlockId>,
}

/// Target of a jump: a block, its scope depth, and the region it's in. A jump from
/// another region has to leave that region first.
#[derive(Clone, Copy, Debug)]
pub struct Jump {
    pub to: BlockId,
    pub depth: usize,
    pub region: Option<usize>,
}

/// Targets of `break` and `continue` in a loop.
#[derive(Clone, Debug)]
pub struct LoopCx {
    pub label: Option<String>,
    pub brk: Jump,
    pub cont: Jump,
    pub uid: u32,
}

/// A way to leave the code being lowered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Exit {
    Break(u32),
    Continue(u32),
    /// `return`. The result is already in the return place; in a generator, this
    /// stops the generator.
    Return,
    /// The enclosing generator stops, with the code that's in
    /// its stop slot.
    GenStop,
    /// `try` or `fail` in a generator. The error is already in `_0`.
    Fail,
}

/// How a generator passes on its items.
#[derive(Clone, Debug)]
pub struct GenCx {
    pub g: Gen,
    /// The continuation, `fn(item) -> i32`
    pub k: Place,
    /// The code to stop the generator with (`i32`)
    pub stop: LocalId,
}

pub struct Fx<'a, 'p> {
    pub l: &'a mut L<'p>,
    pub fr: Frame,
    pub fid: FuncId,
    pub locals: Vec<LocalDecl>,
    pub blocks: Vec<Block>,
    pub done: Vec<bool>,
    pub cur: BlockId,
    /// Place of each local binding.
    pub vars: HashMap<NodeId, Place>,
    /// Concrete checker type of each.
    pub var_cty: HashMap<NodeId, CTy>,
    pub scopes: Vec<Scope<'p>>,
    pub loops: Vec<LoopCx>,
    pub serial: u32,
    /// Clean-up block of an item, keyed by the block that follows it.
    unwind_cache: HashMap<(Option<BlockId>, u32), BlockId>,
    /// For each scope, the result of its last `clean_up`.
    unwind_last: Vec<CleanUp>,
    pub in_cleanup: bool,
    /// Where `return v` stores `v`.
    pub ret_place: Place,
    pub ret_cty: CTy,
    pub gen: Option<GenCx>,
    /// Values that have been computed already, by expression id: lent items, and the
    /// parts of a holder evaluated before its lending call.
    pub cache: HashMap<NodeId, crate::expr::V>,
    pub next_loop: u32,
    /// Code that's lowered in place and later becomes body functions (region.rs).
    pub regions: Vec<crate::region::Region>,
    pub cur_region: Option<usize>,
    /// The region of each block.
    pub block_tag: Vec<Option<usize>>,
    /// Holders being lowered; their lending calls are in regions.
    pub active: std::collections::HashSet<NodeId>,
    /// Set while lowering the lending call of a holder. It gets the callee and
    /// arguments, and no call is emitted.
    pub pending: Option<crate::region::Pending>,
    /// The call expression that should end up in `pending`.
    pub gen_want: Option<NodeId>,
    /// Lending calls of the current holder whose value is wrapped in a
    /// result (`Lend<T> ! E`).
    pub lent: HashMap<NodeId, crate::lend::Lent>,
    /// A read-only argument for a parameter of interface type. It's converted to an
    /// interface value that points to it and owns nothing.
    pub lend_dyn: Option<NodeId>,
    /// An expression whose value doesn't need its own reference (`read_at_once`).
    pub bare: Option<NodeId>,
    /// The scope that owns the new values of a choice, if that isn't the
    /// innermost one (sel.rs).
    pub homes: HashMap<NodeId, usize>,
    /// `fix s = <Seq>`: the sequence, which runs where `s` is used (spec §18.2).
    pub seqs: HashMap<NodeId, crate::seq::SeqP>,
    /// Pairs of `enumerate` that were never created, keyed by the local that represents
    /// them: the index and the place of the item (see `pair`).
    pub pairs: HashMap<LocalId, (crate::expr::V, crate::expr::V)>,
    /// The caller's location, if panics in this function are reported there.
    pub caller: Option<LocalId>,
    /// For each enclosing `with allocator(...)`, the allocator that was current before
    /// it (spec §21.3, rule 2).
    pub outside: Vec<LocalId>,
    /// In a generator, the value of `block.steady` before the outermost `with allocator(...)`.
    pub steady: Option<LocalId>,
    /// For `var b = [x; n]`: the literal, and the name of the variable it should fill
    /// in place (`repeat_lit`). Then the local that was filled, which becomes the
    /// variable. This way the frame only holds the array once.
    pub fill_into: Option<(NodeId, String, CTy)>,
    pub filled: Option<LocalId>,
    /// The source line of the current code, if the program tracks where it
    /// allocates memory.
    here: Option<String>,
    /// The function's result, while the code that leaves the function runs. If that
    /// code panics, the result is dropped too, after everything else.
    result: Option<Item<'p>>,
    /// Set once there is a result. Used if the function has a `return` in a body that
    /// becomes its own function (region.rs).
    has_result: Option<LocalId>,
}

impl<'a, 'p> Fx<'a, 'p> {
    pub fn new(l: &'a mut L<'p>, fid: FuncId, fr: Frame, ret_cty: CTy) -> Fx<'a, 'p> {
        let locals = l.m.funcs[fid.ix()].locals.clone();
        let mut fx = Fx {
            l,
            fr,
            fid,
            locals,
            blocks: Vec::new(),
            done: Vec::new(),
            cur: BlockId(0),
            vars: HashMap::new(),
            var_cty: HashMap::new(),
            scopes: Vec::new(),
            loops: Vec::new(),
            serial: 0,
            unwind_cache: HashMap::new(),
            unwind_last: Vec::new(),
            in_cleanup: false,
            ret_place: Place::local(LocalId(0)),
            ret_cty,
            gen: None,
            cache: HashMap::new(),
            next_loop: 0,
            regions: Vec::new(),
            cur_region: None,
            block_tag: Vec::new(),
            active: std::collections::HashSet::new(),
            pending: None,
            gen_want: None,
            lent: HashMap::new(),
            lend_dyn: None,
            bare: None,
            homes: HashMap::new(),
            seqs: HashMap::new(),
            pairs: HashMap::new(),
            caller: None,
            outside: Vec::new(),
            steady: None,
            fill_into: None,
            filled: None,
            here: None,
            result: None,
            has_result: None,
        };
        fx.cur = fx.new_block();
        fx
    }

    /// Stores the blocks and locals in the module's function.
    pub fn finish(mut self) {
        if !self.done[self.cur.ix()] {
            // End of a function that returns `void` or never returns.
            self.term(Terminator::Unreachable);
        }
        self.outline_all();
        let f = &mut self.l.m.funcs[self.fid.ix()];
        f.locals = std::mem::take(&mut self.locals);
        f.blocks = std::mem::take(&mut self.blocks);
    }

    // ---- basics

    pub fn new_block(&mut self) -> BlockId {
        work(8, &limits::LOWER);
        let id = BlockId(self.blocks.len() as u32);
        self.blocks.push(Block {
            stmts: Vec::new(),
            term: Terminator::Unreachable,
            cleanup: self.in_cleanup,
        });
        self.done.push(false);
        self.block_tag.push(self.cur_region);
        id
    }

    pub fn switch_to(&mut self, b: BlockId) {
        self.cur = b;
    }

    pub fn is_dead(&self) -> bool {
        self.done[self.cur.ix()]
    }

    pub fn push(&mut self, s: Stmt) {
        work(5, &limits::LOWER);
        if self.done[self.cur.ix()] {
            let b = self.new_block();
            self.cur = b;
        }
        self.blocks[self.cur.ix()].stmts.push(s);
    }

    /// The code that follows belongs to the line where `sp` starts.
    pub fn mark(&mut self, sp: zex_syntax::span::Span) {
        if !self.is_dead() {
            let s = self.l.line_mark(sp);
            self.push(s);
            if self.l.at.is_some() && !self.l.m.funcs[self.fid.ix()].is_lib() {
                let at = self.loc(sp);
                self.here = at.rsplit_once(':').map(|(line, _)| line.to_string());
            }
        }
    }

    pub fn assign(&mut self, p: Place, r: Rvalue) {
        self.push(Stmt::Assign(p, r));
    }

    /// Terminates the current block. Any code after it goes to a new, unreachable
    /// block, which gets removed later.
    pub fn term(&mut self, t: Terminator) {
        if self.done[self.cur.ix()] {
            let b = self.new_block();
            self.cur = b;
        }
        let c = self.cur.ix();
        self.blocks[c].term = t;
        self.done[c] = true;
        let b = self.new_block();
        self.cur = b;
    }

    pub fn goto(&mut self, b: BlockId) {
        self.term(Terminator::Goto(b));
    }

    pub fn new_local(&mut self, ty: TyId, kind: LocalKind, name: Option<String>) -> LocalId {
        let id = LocalId(self.locals.len() as u32);
        work(3, &limits::LOWER);
        self.locals.push(LocalDecl { ty, kind, name });
        id
    }

    pub fn local_ty(&self, l: LocalId) -> TyId {
        self.locals[l.ix()].ty
    }

    /// A local that's never dropped.
    pub fn plain(&mut self, ty: TyId) -> LocalId {
        self.new_local(ty, LocalKind::Plain, None)
    }

    /// A temporary for a value of type `ty`. If the type needs dropping, it's an owner
    /// in the innermost scope.
    pub fn temp(&mut self, ty: TyId) -> LocalId {
        if self.l.m.needs_drop(ty) {
            let l = self.new_local(ty, LocalKind::Owner, None);
            self.add_owner(l);
            l
        } else {
            self.plain(ty)
        }
    }

    /// A local for a named variable. If it needs dropping, the innermost block scope owns it.
    pub fn var_local(&mut self, ty: TyId, name: &str) -> LocalId {
        if self.l.m.needs_drop(ty) {
            let l = self.new_local(ty, LocalKind::Owner, Some(name.to_string()));
            self.add_owner_at(l, false);
            l
        } else {
            self.new_local(ty, LocalKind::Plain, Some(name.to_string()))
        }
    }

    pub fn place_ty(&mut self, p: &Place) -> TyId {
        match self.l.m.place_ty_in(&self.locals, p) {
            Ok(t) => t,
            Err(e) => {
                let name = self.l.m.funcs[self.fid.ix()].name.clone();
                self.l.err(format!("in `{name}`: {e}"));
                self.l.m.intern(Ty::Void)
            }
        }
    }

    // ---- scopes

    pub fn push_scope(&mut self, kind: ScopeK) {
        self.scopes.push(Scope {
            kind,
            items: Items::default(),
        });
    }

    pub(crate) fn next_serial(&mut self) -> u32 {
        self.serial += 1;
        self.serial
    }

    /// Adds an owner to the innermost scope.
    pub fn add_owner(&mut self, l: LocalId) {
        self.add_owner_at(l, true);
    }

    /// Adds an owner to the innermost scope (`temps`), or to the innermost one that
    /// isn't for temporaries.
    pub fn add_owner_at(&mut self, l: LocalId, temps: bool) {
        let i = if temps {
            self.scopes.len().saturating_sub(1)
        } else {
            self.block_scope()
        };
        self.add_owner_in(l, i);
    }

    /// The innermost scope that isn't for temporaries.
    pub fn block_scope(&self) -> usize {
        self.scopes
            .iter()
            .rposition(|x| x.kind != ScopeK::Temps)
            .unwrap_or(0)
    }

    /// Adds an owner to scope `i`.
    pub fn add_owner_in(&mut self, l: LocalId, i: usize) {
        let s = self.next_serial();
        if self.scopes.is_empty() {
            self.push_scope(ScopeK::Fn);
        }
        let sc = &mut self.scopes[i];
        let at = sc
            .items
            .iter()
            .position(|x| !matches!(x.k, ItemK::Owner(_)))
            .unwrap_or(sc.items.len());
        // The flag of a running closure is reset only after all owners are gone.
        let at = match sc.items.iter().position(|x| matches!(x.k, ItemK::Idle(_))) {
            Some(i) => at.max(i + 1),
            None => at,
        };
        sc.items.insert(
            at,
            Item {
                serial: s,
                k: ItemK::Owner(l),
            },
        );
    }

    pub fn add_defer(&mut self, e: &'p Expr) {
        let s = self.next_serial();
        let i = self
            .scopes
            .iter()
            .rposition(|x| x.kind != ScopeK::Temps)
            .unwrap_or(0);
        self.scopes[i].items.push(Item {
            serial: s,
            k: ItemK::Defer(e),
        });
    }

    pub fn add_intr(&mut self, name: &'static str, p: Place, t: TyId, tys: Vec<TyId>) {
        let s = self.next_serial();
        let i = self.scopes.len() - 1;
        self.scopes[i].items.push(Item {
            serial: s,
            k: ItemK::Intr(name, p, t, tys),
        });
    }

    /// Appends to the innermost scope, so that it runs first.
    pub fn add_item(&mut self, k: ItemK<'p>) {
        let serial = self.next_serial();
        if let Some(s) = self.scopes.last_mut() {
            s.items.push(Item { serial, k });
        }
    }

    /// Removes the item for owner `l`, whose value has been passed on.
    pub fn unregister(&mut self, l: LocalId) {
        for sc in self.scopes.iter_mut().rev() {
            if let Some(i) = sc
                .items
                .iter()
                .position(|x| matches!(x.k, ItemK::Owner(o) if o == l))
            {
                sc.items.remove(i);
                return;
            }
        }
    }

    /// Ends the innermost scope, running its defers and dropping its owners.
    pub fn pop_scope(&mut self) {
        loop {
            let Some(sc) = self.scopes.last_mut() else {
                return;
            };
            let Some(it) = sc.items.pop() else {
                break;
            };
            if !self.is_dead() {
                self.run_item(&it);
            }
        }
        self.scopes.pop();
    }

    /// Ends the innermost scope if only some paths through an expression enter it. Its
    /// values live until the end of the statement like all others (spec §16.1), because
    /// the value of the expression may be a view of one.
    pub fn pop_keep(&mut self) {
        let top = self.scopes.len() - 1;
        if top > 0 && !self.is_dead() {
            let (kept, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut *self.scopes[top].items)
                .into_iter()
                .partition(|i| matches!(i.k, ItemK::Owner(_)));
            *self.scopes[top].items = rest;
            self.scopes[top - 1].items.extend(kept);
        }
        self.pop_scope();
    }

    /// Runs the exits of all scopes above `depth`, as for a jump out of them. The
    /// scopes stay in place for the code that follows.
    pub fn exits_to(&mut self, depth: usize) {
        // Pop from a copy and restore the original scopes unchanged. To `clean_up`, a copy
        // is a different list of items.
        let copy = self.scopes.clone();
        let saved = std::mem::replace(&mut self.scopes, copy);
        let items = saved.iter().map(|s| 1 + s.items.len()).sum::<usize>();
        work(items / 4, &limits::LOWER);
        while self.scopes.len() > depth {
            let it = self.scopes.last_mut().and_then(|s| s.items.pop());
            match it {
                Some(it) => {
                    if !self.is_dead() {
                        self.run_item(&it);
                    }
                }
                None => {
                    self.scopes.pop();
                }
            }
        }
        self.scopes = saved;
    }

    fn run_item(&mut self, it: &Item<'p>) {
        match &it.k {
            ItemK::Owner(l) => self.drop_place(Place::local(*l)),
            ItemK::Drop(p) => self.drop_place(p.clone()),
            ItemK::Glue(f) => {
                let void = self.l.void();
                let d = self.plain(void);
                let a = Operand::Copy(Place::local(LocalId(1)));
                self.call(Callee::Func(*f), vec![a], Place::local(d), false);
            }
            ItemK::Free(t) => {
                let size = self.l.m.layout(*t);
                self.free_memory(Operand::Copy(Place::local(LocalId(1))), size);
            }
            ItemK::Result(f) => {
                // When leaving without a panic, the result is kept.
                if !self.in_cleanup {
                    return;
                }
                let (yes, on) = (self.new_block(), self.new_block());
                let is = Operand::Copy(Place::local(*f));
                self.term(Terminator::Branch(is, yes, on));
                self.switch_to(yes);
                let p = Place::local(LocalId(0));
                let t = self.place_ty(&p);
                let r = self.ref_of(p, t, true);
                let pt = self.l.m.intern(Ty::Ptr(t, true));
                let q = self.plain(pt);
                self.assign(Place::local(q), Rvalue::Use(r));
                let v = self.new_local(t, LocalKind::Owner, None);
                let o = Operand::Move(Place::local(q).deref());
                self.assign(Place::local(v), Rvalue::Use(o));
                self.drop_place(Place::local(v));
                self.goto(on);
                self.switch_to(on);
            }
            ItemK::Idle(p) => {
                let bt = self.l.bool_t();
                let no = Operand::Const(Const::Bool(false), bt);
                self.assign(p.clone(), Rvalue::Use(no));
            }
            ItemK::Defer(e) => {
                // A defer is lowered once per exit, at a different scope
                // depth each time.
                let homes = std::mem::take(&mut self.homes);
                self.mark(e.span);
                let ends = !self.in_cleanup;
                if ends {
                    self.push(Stmt::Tidy(true));
                }
                self.push_scope(ScopeK::Temps);
                let v = self.expr(e);
                self.discard(v);
                self.pop_scope();
                if ends && !self.is_dead() {
                    self.push(Stmt::Tidy(false));
                }
                self.homes = homes;
            }
            ItemK::Intr(name, p, t, tys) => {
                let ptr = self.l.m.intern(Ty::Ptr(*t, true));
                let a = self.plain(ptr);
                self.assign(Place::local(a), Rvalue::Ref(p.clone(), true));
                let void = self.l.void();
                let args = vec![Operand::Copy(Place::local(a))];
                self.intr(name, tys.clone(), args, void);
            }
        }
    }

    /// Destroys the value at `p`.
    pub fn drop_place(&mut self, place: Place) {
        let target = self.new_block();
        let unwind = self.unwind();
        self.term(Terminator::Drop {
            place,
            flag: None,
            target,
            unwind,
        });
        self.switch_to(target);
    }

    /// Clean-up path for a panic at this point: the items of all scopes, innermost
    /// first, then `resume`. `None` if there's nothing to clean up, or if we're already
    /// doing so (a second panic aborts).
    pub fn unwind(&mut self) -> Option<BlockId> {
        if self.in_cleanup {
            return None;
        }
        self.clean_up(self.scopes.len())
    }

    /// Clean-up for the outer `n` scopes. Blocks are shared as long as the items are
    /// the same, starting from the outermost, so only the rest is created.
    fn clean_up(&mut self, n: usize) -> Option<BlockId> {
        let mut next = None;
        let mut looked = 0;
        // First item without a clean-up block, as scope (0 is the result) and index.
        let mut first = None;
        if let Some(i) = &self.result {
            looked += 1;
            match self.unwind_cache.get(&(next, i.serial)) {
                Some(&b) => next = Some(b),
                None => first = Some((0, 0)),
            }
        }
        if self.unwind_last.len() < n + 1 {
            self.unwind_last.resize(n + 1, CleanUp::default());
        }
        for g in 1..=n {
            if first.is_some() {
                break;
            }
            let prev = next;
            let items = &mut self.scopes[g - 1].items;
            let last = &mut self.unwind_last[g];
            if last.id != items.id || last.prev != prev {
                *last = CleanUp {
                    id: items.id,
                    prev,
                    blocks: Vec::new(),
                };
            }
            // Unchanged items followed by the same clean-up have the same blocks, because
            // entries are never removed from the map below.
            let same = last.blocks.len().min(items.take_same()).min(items.len());
            last.blocks.truncate(same);
            next = last.blocks.last().copied().or(prev);
            for (j, i) in items.iter().enumerate().skip(same) {
                looked += 1;
                match self.unwind_cache.get(&(next, i.serial)) {
                    Some(&b) => {
                        next = Some(b);
                        last.blocks.push(b);
                    }
                    None => {
                        first = Some((g, j));
                        break;
                    }
                }
            }
        }
        let mut rest: Vec<Item<'p>> = Vec::new();
        if let Some((g, j)) = first {
            let groups = std::iter::once(self.result.as_slice())
                .chain(self.scopes[..n].iter().map(|s| &s.items[..]));
            for (k, items) in groups.enumerate().skip(g) {
                let from = if k == g { j } else { 0 };
                rest.extend(items[from..].iter().cloned());
            }
        }
        work(1 + looked / 8 + rest.len() / 8 + n / 8, &limits::LOWER);
        for it in rest {
            let saved_cur = self.cur;
            let saved_scopes = std::mem::take(&mut self.scopes);
            self.in_cleanup = true;
            let start = self.new_block();
            self.switch_to(start);
            self.push_scope(ScopeK::Temps);
            self.run_item(&it);
            self.pop_scope();
            match next {
                Some(n) => self.goto(n),
                None => self.term(Terminator::Resume),
            }
            self.in_cleanup = false;
            self.scopes = saved_scopes;
            self.cur = saved_cur;
            self.unwind_cache.insert((next, it.serial), start);
            next = Some(start);
        }
        next
    }

    // ---- calls

    /// Emits a call that continues in a new block, or doesn't return if `never`.
    pub fn call(&mut self, callee: Callee, args: Vec<Operand>, dest: Place, never: bool) {
        if let (Some(g), Some(at), false) = (
            self.l.at,
            &self.here,
            matches!(callee, Callee::Intrinsic(..)),
        ) {
            let at = Const::CStr(at.clone());
            let ty = self.l.m.globals[g.ix()].ty;
            let place = Place {
                root: Root::Global(g),
                proj: Vec::new(),
            };
            self.assign(place, Rvalue::Use(Operand::Const(at, ty)));
        }
        let unwind = self.unwind();
        if never {
            self.term(Terminator::Call {
                callee,
                args,
                dest,
                target: None,
                unwind,
            });
            return;
        }
        let next = self.new_block();
        self.term(Terminator::Call {
            callee,
            args,
            dest,
            target: Some(next),
            unwind,
        });
        self.switch_to(next);
    }

    /// Calls C. Needs a clean-up path only if a task can leave from inside the call (`leaves`).
    pub fn call_c(&mut self, callee: Callee, args: Vec<Operand>, dest: Place, never: bool) {
        let unwind = match callee {
            Callee::C(c) if self.l.m.leaves(c) => self.unwind(),
            _ => None,
        };
        let target = (!never).then(|| self.new_block());
        self.term(Terminator::Call {
            callee,
            args,
            dest,
            target,
            unwind,
        });
        if let Some(b) = target {
            self.switch_to(b);
        }
    }

    /// Calls a runtime operation with a result of type `ret`. If `lib/` implements it
    /// in Zex, this calls the instance.
    pub fn intr(&mut self, name: &str, tys: Vec<TyId>, args: Vec<Operand>, ret: TyId) -> LocalId {
        if let Some(d) = self.l.lib_fn(name) {
            return self.lib_call(d, name, &tys, args, ret);
        }
        let d = self.temp(ret);
        let never = matches!(self.l.m.ty(ret), Ty::Never);
        let callee = Callee::Intrinsic(name.to_string(), tys);
        if no_panic(name) {
            let next = self.new_block();
            self.term(Terminator::Call {
                callee,
                args,
                dest: Place::local(d),
                target: Some(next),
                unwind: None,
            });
            self.switch_to(next);
            return d;
        }
        self.call(callee, args, Place::local(d), never);
        d
    }

    /// Calls the `lib/` function known as `name`, which returns nothing.
    pub fn call_named(&mut self, name: &str, tys: &[TyId], args: Vec<Operand>, void: TyId) {
        match self.l.lib_fn(name) {
            Some(d) => {
                self.lib_call(d, name, tys, args, void);
            }
            None => self.l.err(format!("no `{name}` in `lib/`")),
        }
    }

    fn lib_call(
        &mut self,
        d: zex_check::types::DefId,
        name: &str,
        tys: &[TyId],
        args: Vec<Operand>,
        ret: TyId,
    ) -> LocalId {
        let dest = self.temp(ret);
        let f = match self.l.lib_inst(d, tys) {
            Some(f) if !self.l.at_caller(d) => f,
            _ => {
                let ts: Vec<String> = tys.iter().map(|t| self.l.m.ty_name(*t)).collect();
                self.l.err(format!("no `{name}` for `{}`", ts.join(", ")));
                return dest;
            }
        };
        let want: Vec<TyId> = {
            let func = self.l.m.func(f);
            (1..=func.params).map(|i| func.locals[i].ty).collect()
        };
        let args = args
            .into_iter()
            .zip(want)
            .map(|(o, t)| self.fit(o, t))
            .collect();
        let never = matches!(self.l.m.ty(ret), Ty::Never);
        self.call(Callee::Func(f), args, Place::local(dest), never);
        dest
    }

    /// Adapts an argument to a parameter of type `t`, which may want the
    /// value or its address.
    fn fit(&mut self, o: Operand, t: TyId) -> Operand {
        let from = match &o {
            Operand::Copy(p) | Operand::Move(p) => self.place_ty(p),
            Operand::Const(_, t) => *t,
        };
        if from == t {
            return o;
        }
        match (self.l.m.ty(from).clone(), self.l.m.ty(t).clone()) {
            (Ty::Ptr(x, _), _) if x == t => {
                let l = self.plain(from);
                self.assign(Place::local(l), Rvalue::Use(o));
                Operand::Copy(Place::local(l).deref())
            }
            (_, Ty::Ptr(x, m)) if x == from => {
                let p = match o {
                    Operand::Copy(p) | Operand::Move(p) => p,
                    o => {
                        let l = self.plain(from);
                        self.assign(Place::local(l), Rvalue::Use(o));
                        Place::local(l)
                    }
                };
                self.ref_of(p, from, m)
            }
            (Ty::Ptr(..), Ty::Raw(_)) => self.cast(o, t),
            _ => o,
        }
    }

    /// An empty list, map or set. Doesn't allocate.
    pub fn empty_coll(&mut self, t: TyId) -> LocalId {
        let fs: Vec<TyId> = match self.l.m.colls.get(&t) {
            Some(fs) => fs.iter().map(|f| f.ty).collect(),
            None => {
                self.l.err("internal: a collection without fields");
                Vec::new()
            }
        };
        let mut ops = Vec::new();
        for f in fs {
            ops.push(match self.l.m.ty(f).clone() {
                // A non-null address that no block can have.
                Ty::Raw(x) => {
                    let u = self.l.m.intern(Ty::Int(IntK::Usize));
                    let a = i128::from(self.l.m.layout(x).1);
                    self.cast(Operand::Const(Const::Int(a, IntK::Usize), u), f)
                }
                Ty::Int(k) => Operand::Const(Const::Int(0, k), f),
                Ty::Map(..) => Operand::Move(Place::local(self.empty_coll(f))),
                _ => {
                    self.l
                        .err("a field of a collection that has no empty value");
                    return self.temp(t);
                }
            });
        }
        let r = self.temp(t);
        self.assign(Place::local(r), Rvalue::Aggregate(AggKind::Coll, ops));
        r
    }

    /// Creates a list containing the values `ops`.
    pub fn list_of(&mut self, e: TyId, ops: Vec<Operand>) -> LocalId {
        let lz = self.l.list_ty(e);
        if ops.is_empty() {
            return self.empty_coll(lz);
        }
        let it = self.l.int_t();
        let n = Operand::Const(Const::Int(ops.len() as i128, IntK::Int), it);
        let l = self.intr("list.with_room", vec![e], vec![n.clone()], lz);
        let lp = Place::local(l);
        let rt = self.l.m.intern(Ty::Raw(e));
        let p = self.plain(rt);
        self.assign(Place::local(p), Rvalue::Use(Operand::Copy(lp.field(0))));
        for (i, o) in ops.into_iter().enumerate() {
            self.assign(
                Place::local(p).with(Proj::ConstIndex(i as u64)),
                Rvalue::Use(o),
            );
        }
        self.assign(lp.field(1), Rvalue::Use(n));
        l
    }

    /// Starts a path that ends in a panic. The strings created for its message are
    /// cleaned up with it and don't exist on other paths.
    pub fn bad_path(&mut self, b: BlockId) {
        self.switch_to(b);
        self.push_scope(ScopeK::Temps);
    }

    /// Ends a path started by `bad_path` with a panic. Lowering
    /// continues in `on`.
    pub fn bad_end(&mut self, msg: Operand, loc: String, on: BlockId) {
        let unwind = self.unwind();
        self.term(Terminator::Panic {
            msg,
            loc,
            never: false,
            unwind,
        });
        self.scopes.pop();
        self.switch_to(on);
    }

    /// Ends the current path with a runtime operation that panics, with a
    /// message made from `args`.
    pub fn panic_intr(&mut self, name: &str, mut args: Vec<Operand>, loc: String) {
        args.push(self.l.at(loc));
        let nt = self.l.m.intern(Ty::Never);
        self.intr(name, vec![], args, nt);
    }

    /// Panics at `loc` with a constant message.
    pub fn panic_const(&mut self, msg: String, loc: String) {
        let s = self.l.str_t();
        let unwind = self.unwind();
        self.term(Terminator::Panic {
            msg: Operand::Const(Const::Str(msg), s),
            loc,
            never: false,
            unwind,
        });
    }

    /// Branches on `cond`. If it's true, execution continues with the code that
    /// follows, otherwise it panics with `msg`.
    pub fn assert_or_panic(&mut self, cond: Operand, msg: Operand, loc: String) {
        let ok = self.new_block();
        let bad = self.new_block();
        self.term(Terminator::Branch(cond, ok, bad));
        self.switch_to(bad);
        let unwind = self.unwind();
        self.term(Terminator::Panic {
            msg,
            loc,
            never: false,
            unwind,
        });
        self.switch_to(ok);
    }

    // ---- exits

    /// Returns from the function with code `c` (generators).
    pub fn return_code(&mut self, c: i128) {
        self.exits_to(0);
        let i = self.l.i32_t();
        let k = Operand::Const(Const::Int(c, IntK::I32), i);
        self.set_code(k);
        self.term(Terminator::Return);
    }

    /// Stores a generator's code in `_0`, as `ok(c)` if it's fallible.
    fn set_code(&mut self, k: Operand) {
        let i = self.l.i32_t();
        let rt = self.locals[0].ty;
        if rt == i {
            self.assign(Place::local(LocalId(0)), Rvalue::Use(k));
        } else {
            self.assign(
                Place::local(LocalId(0)),
                Rvalue::Aggregate(AggKind::Res(false), vec![k]),
            );
        }
    }

    /// The exit that `try` and `fail` take once the error is in the return place.
    pub fn ret_exit(&self) -> Exit {
        if self.gen.is_some() {
            Exit::Fail
        } else {
            Exit::Return
        }
    }

    /// A jump to `to` with the current scopes.
    pub fn jump_here(&self, to: BlockId) -> Jump {
        Jump {
            to,
            depth: self.scopes.len(),
            region: self.cur_region,
        }
    }

    /// Leaves the code being lowered through exit `x`.
    pub fn do_exit(&mut self, x: Exit) {
        let place = match x {
            Exit::Return if self.gen.is_none() => Some(self.ret_place.clone()),
            Exit::Fail => Some(Place::local(LocalId(0))),
            _ => None,
        };
        if let (Some(p), false) = (place, self.in_cleanup) {
            let t = self.place_ty(&p);
            if self.l.m.needs_drop(t) {
                if self.cur_region.is_some() && self.has_result.is_none() {
                    self.flag_result();
                }
                match self.has_result {
                    Some(f) => self.set_flag(f, true),
                    None => {
                        // Use the same item for every `return`, so that they share
                        // the clean-up code.
                        let (serial, k) = (0, ItemK::Drop(p.clone()));
                        self.result = Some(Item { serial, k });
                    }
                }
                if let Some(l) = self.outside.first() {
                    self.rehome(p, Operand::Copy(Place::local(*l)));
                }
            }
        }
        self.leave(x);
        self.result = None;
    }

    pub(crate) fn set_flag(&mut self, f: LocalId, v: bool) {
        let bt = self.l.bool_t();
        let c = Operand::Const(Const::Bool(v), bt);
        self.assign(Place::local(f), Rvalue::Use(c));
    }

    /// Creates the flag that says whether there is a result, and the clean-up paths
    /// that test it. Each belongs to the code around its region.
    fn flag_result(&mut self) {
        let bt = self.l.bool_t();
        let f = self.plain(bt);
        let no = Operand::Const(Const::Bool(false), bt);
        self.blocks[0]
            .stmts
            .insert(0, Stmt::Assign(Place::local(f), Rvalue::Use(no)));
        self.has_result = Some(f);
        let serial = self.next_serial();
        let k = ItemK::Result(f);
        self.scopes[0].items.insert(0, Item { serial, k });
        let mut open = Vec::new();
        let mut r = self.cur_region;
        while let Some(i) = r {
            open.push(i);
            r = self.regions[i].parent;
        }
        let here = self.cur_region;
        for i in open.into_iter().rev() {
            self.regions[i].snapshot[0] += 1;
            self.cur_region = self.regions[i].parent;
            let base = self.regions[i].base;
            self.regions[i].base_unwind = self.clean_up(base);
        }
        self.cur_region = here;
    }

    fn leave(&mut self, x: Exit) {
        if let Exit::Break(uid) | Exit::Continue(uid) = x {
            let Some(lc) = self.loops.iter().rev().find(|l| l.uid == uid).cloned() else {
                self.l.err("a jump to a loop that is not there");
                self.term(Terminator::Unreachable);
                return;
            };
            let j = if matches!(x, Exit::Break(_)) {
                lc.brk
            } else {
                lc.cont
            };
            if j.region == self.cur_region {
                self.exits_to(j.depth);
                self.goto(j.to);
                return;
            }
        }
        if let Some(r) = self.cur_region {
            // Leave the region first. The code around it takes it from there.
            let base = self.regions[r].base;
            self.exits_to(base);
            let b = self.region_exit(r, x);
            self.goto(b);
            return;
        }
        match x {
            Exit::Break(_) | Exit::Continue(_) => {
                self.l.err("a jump to a loop outside the function");
                self.term(Terminator::Unreachable);
            }
            Exit::Return if self.gen.is_some() => self.return_code(0),
            Exit::Return | Exit::Fail => {
                self.exits_to(0);
                self.term(Terminator::Return);
            }
            Exit::GenStop => {
                let Some(stop) = self.gen.as_ref().map(|g| g.stop) else {
                    self.l.err("a generator stop outside a generator");
                    self.term(Terminator::Unreachable);
                    return;
                };
                self.exits_to(0);
                self.set_code(Operand::Copy(Place::local(stop)));
                self.term(Terminator::Return);
            }
        }
    }

    // ---- types

    pub fn subst(&mut self, t: CTy) -> CTy {
        let fr = self.fr.clone();
        self.l.subst(t, &fr)
    }

    /// Concrete type of an expression, after coercion by the checker.
    pub fn ety(&mut self, e: &Expr) -> CTy {
        let t = self
            .l
            .p
            .expr_ty
            .get(&e.id)
            .copied()
            .unwrap_or(zex_check::types::VOID);
        self.subst(t)
    }

    /// Type of an expression before coercion.
    pub fn raw_ety(&mut self, e: &Expr) -> CTy {
        match self.l.p.raw_tys.get(&e.id).copied() {
            Some(t) => self.subst(t),
            None => self.ety(e),
        }
    }

    pub fn zty(&mut self, t: CTy) -> TyId {
        self.l.ty(t)
    }

    pub fn is_never(&self, t: CTy) -> bool {
        matches!(self.l.ct(t), CT::Never)
    }
}
