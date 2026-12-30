//! Overflow checks that `lib/` knows can never fail.
//!
//! An overflow in the program panics in every build. But some library functions
//! compute with addresses in existing memory or with the number of existing things,
//! and those always fit. Such functions are marked `@no_overflow`. Debug builds
//! still check them, so that the library's tests catch a wrong claim, while release
//! builds leave the check out.

use crate::ir::*;
use crate::range;

/// Marks the checks in the functions `sure`. This has to happen before inlining, so
/// that checks from user code or added by lowering keep their own.
pub fn mark(m: &mut Module, sure: &[FuncId]) {
    for f in sure {
        for b in &mut m.funcs[f.ix()].blocks {
            if let Terminator::Panic {
                msg: Operand::Const(Const::Str(s), _),
                loc,
                never,
                ..
            } = &mut b.term
            {
                *never = s == "integer overflow" && loc.starts_with('<');
            }
        }
    }
}

/// Removes the marked checks in release builds. If a claim is wrong, the result
/// wraps around as if the library had used `wrapping_add`, which isn't undefined
/// behavior that the C compiler could exploit.
pub fn leave_out(m: &mut Module) {
    for f in &mut m.funcs {
        let sure = |b: &BlockId| {
            let t = &f.blocks[b.ix()].term;
            matches!(t, Terminator::Panic { never: true, .. })
        };
        let mut tests = Vec::new();
        for (b, blk) in f.blocks.iter().enumerate() {
            if let Terminator::Branch(_, x, y) = &blk.term {
                match (sure(x), sure(y)) {
                    (true, false) => tests.push((b, *y)),
                    (false, true) => tests.push((b, *x)),
                    _ => {}
                }
            }
        }
        if !tests.is_empty() {
            range::leave_out(f, &tests);
        }
    }
}
