//! Limits on the size of a header. Headers are untrusted, and none of them should
//! be able to use up all memory, all the stack or all day.

/// Preprocessed header, in bytes.
pub const BYTES: usize = 256 << 20;
/// Top-level declarations.
pub const DECLS: usize = 1 << 20;
/// Tokens in one declaration. Longer ones aren't translated.
pub const TOKENS: usize = 1 << 20;
/// Nested brackets.
pub const NESTING: usize = 256;
/// Distinct types in the whole header.
pub const TYPES: usize = 1 << 20;
/// Pointers to pointers, functions that take functions, and so on. A type nested
/// deeper isn't translated.
pub const DEPTH: u16 = 32;
/// Names in a type when written out in full.
pub const WEIGHT: u32 = 256;
/// Seconds for each run of the C compiler.
pub const SECONDS: u64 = 60;
/// Bytes of memory for the C compiler, on systems where we can limit it.
pub const MEMORY: u64 = 4 << 30;
/// Bytes in a `struct`.
pub const RECORD: u64 = 1 << 30;
/// Declarations, fields and variants in the output. The time Zex's checker needs
/// for types is quadratic in this.
pub const RESULT: usize = 1 << 16;
/// Bytes in the expansion of a macro that might be a constant.
pub const MACRO: usize = 1 << 16;
