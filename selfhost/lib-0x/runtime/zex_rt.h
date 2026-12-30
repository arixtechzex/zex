/* The C part of Zex programs (M2-PLAN §5.4, §5.5, §5.7).
 *
 * Generated code includes this header. It holds the scalar helpers, the
 * layout of the values the compiler knows about, panics and unwinding, and
 * the thin layer over the operating system. Names start with `zx_`. */
#ifndef ZEX_RT_H
#define ZEX_RT_H

#include <math.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#define ZX_COLD __attribute__((cold, noinline))
#define ZX_NORETURN __attribute__((noreturn, cold, noinline))
#define ZX_UNUSED __attribute__((unused))
#define ZX_INLINE static inline ZX_UNUSED
#define ZX_LIKELY(x) __builtin_expect(!!(x), 1)
#define ZX_UNLIKELY(x) __builtin_expect(!!(x), 0)

/* In a release build the whole program is one file: its functions are
 * static, and the clean-up code of a frame goes into its landing pads. */
#ifdef ZX_RELEASE
#define ZX_FN static ZX_UNUSED
#define ZX_DATA static ZX_UNUSED
#define ZX_DATA_OF static ZX_UNUSED
#define ZX_CLEANUP static inline ZX_UNUSED __attribute__((always_inline))
#define ZX_CLEANUP_LARGE static ZX_UNUSED __attribute__((noinline))
/* Nothing else reaches what the result points to. In a debug build the record
 * of an allocator does: it knows its blocks. */
#define ZX_FRESH __attribute__((malloc))
/* The call changes nothing: a second one like it is not needed, which the C
 * compiler only sees while they are calls. */
#define ZX_PURE __attribute__((pure, noinline))
/* gcc puts only tiny functions into their callers when nobody says `inline`. */
#ifdef __clang__
#define ZX_SMALL
#else
#define ZX_SMALL inline
#endif
/* `@inline` and `@noinline`; `@cold` is ZX_COLD. */
#define ZX_HINT inline
#define ZX_APART __attribute__((noinline))
#else
#define ZX_HINT
#define ZX_APART
#define ZX_FRESH
#define ZX_PURE
#define ZX_SMALL
#define ZX_FN
#define ZX_DATA
#define ZX_DATA_OF extern
#define ZX_CLEANUP static ZX_UNUSED
#define ZX_CLEANUP_LARGE static ZX_UNUSED
#endif

/* A parameter that is a borrow (M2-PLAN §5.4.1): nothing else reaches what a
 * `mut` one points to while the function runs, and nothing changes what a
 * read one points to. Both are there to be read. Only the parameters of named
 * functions say so; nothing else in generated code may. */
#if defined(__clang__) || defined(__GNUC__)
#define ZX_MUT(T, p) T p[restrict static 1]
#define ZX_REF(T, p) const T p[restrict static 1]
#else
#define ZX_MUT(T, p) T *p
#define ZX_REF(T, p) const T *p
#endif

/* Ends a program that has come to a place where it cannot come: the compiler has
 * made an error. Nothing is cleaned up, as nothing is sure any more. */
ZX_NORETURN void zx_unreachable(void);

/* How many elements a list has: what the C compiler cannot know about it. This
 * is the only place where it is told something that no test before has shown.
 * `lib/alloc/list.zex` gives the reason (`count`); it does not rest on what the
 * compiler has found out about the program. A debug build looks. */
static inline ZX_UNUSED __attribute__((always_inline)) int64_t zx_count(int64_t n, int64_t most) {
    if (n < 0 || n > most) {
#ifdef ZX_RELEASE
        __builtin_unreachable();
#else
        zx_unreachable();
#endif
    }
    return n;
}

/* The same for the bytes of a `str` or `bytes`: no machine has an address space
 * of 2^60 bytes. */
static inline ZX_UNUSED __attribute__((always_inline)) int64_t zx_len(int64_t n) {
    return zx_count(n, (int64_t)1 << 60);
}

/* ------------------------------------------------------------- values */

/* What the compiler takes the size and alignment of a type to be. */
#define ZX_LAYOUT(T, size, align) \
    _Static_assert(sizeof(T) == (size) && _Alignof(T) == (align), "layout of " #T)

/* `void` as a field, an element or an argument. */
typedef struct zx_void {
} zx_void;
#define ZX_VOID ((zx_void){})
/* Where a pointer to a `void` points. */
static zx_void zx_nothing ZX_UNUSED;

/* `str` and `bytes`: `block` is NULL for constants, else the counted block
 * the bytes live in. */
typedef struct zx_block {
    int64_t count;
} zx_block;

typedef struct zx_str {
    const uint8_t *ptr;
    int64_t len;
    zx_block *block;
} zx_str;

/* A text as three parameters, and as three arguments. */
#define ZX_WORDS(p) const uint8_t *p##_ptr, int64_t p##_len, zx_block *p##_block
#define ZX_GIVE(s) (s).ptr, (s).len, (s).block
#define ZX_STR(s, n) ((zx_str){(const uint8_t *)(s), (n), NULL})

typedef void (*zx_code)(void);

/* The start of every vtable; the methods follow. `free` ends the data and
 * gives its block back. `move` moves both to the allocator `to`; NULL when
 * the program never asks for that. */
typedef struct zx_vt {
    void (*free)(void *);
    uint8_t *(*move)(void *, uint8_t *to);
} zx_vt;

/* A function value: `code` takes `env` first. `own` is for an owned
 * environment; NULL when the environment is in the frame that made it. */
typedef struct zx_fn {
    zx_code code;
    void *env;
    const zx_vt *own;
} zx_fn;

/* An interface value. */
typedef struct zx_dyn {
    void *data;
    const void *vt;
} zx_dyn;

/* ------------------------------------------------------------- panics */

/* Prints the message and unwinds to the nearest boundary. */
ZX_NORETURN void zx_panic(zx_str msg, const char *loc);

/* The boundary to C (LANGUAGE §23). `ZX_SYMBOL` gives a function the name the
 * linker knows. Between `ZX_FROM_C` and `ZX_BACK_TO_C` a panic must not leave
 * the function. */
#define ZX_TEXT_(x) #x
#define ZX_TEXT(x) ZX_TEXT_(x)
#define ZX_SYMBOL(name) __asm__(ZX_TEXT(__USER_LABEL_PREFIX__) name)
void zx_left_to_c(bool *inside);
#define ZX_FROM_C bool zx_inside __attribute__((cleanup(zx_left_to_c))) = true
#define ZX_BACK_TO_C zx_inside = false

ZX_NORETURN void zx_panic_overlap(const char *fn, const char *loc);
ZX_INLINE bool zx_overlap(const void *a, size_t na, const void *b, size_t nb) {
    uintptr_t x = (uintptr_t)a, y = (uintptr_t)b;
    return x < y + nb && y < x + na;
}
ZX_NORETURN void zx_panic_index(int64_t i, int64_t len, const char *loc);
/* `i` has the bits of a `u64` or `usize`. */
ZX_NORETURN void zx_panic_index_u64(int64_t i, int64_t len, const char *loc);
ZX_NORETURN void zx_panic_slice(int64_t lo, int64_t hi, int64_t len, const char *loc);
ZX_NORETURN void zx_panic_overflow(const char *loc);
ZX_NORETURN void zx_panic_at(const char *msg, const char *loc);

/* ------------------------------------------------------------- memory */

/* Never NULL; running out of memory is a panic. */
void *zx_alloc(size_t size);
/* For `lib/alloc/block.zex`, which says what it does. */
void zx_still_used(int64_t blocks, int8_t *at);
/* `fails`: a test that runs fails with it. */
void zx_report(int8_t *what, int64_t blocks, bool fails);
void zx_report_help(int8_t *help);
void zx_report_place(int64_t blocks, int64_t bytes, int8_t *at);
bool zx_same_text(int8_t *a, int8_t *b);
bool zx_kept_at(int8_t *at);

/* `std.mem`: `n` values of `size` bytes. */
ZX_INLINE void zx_mem_copy(void *to, const void *from, uint64_t n, size_t size) {
    if (n != 0) {
        memmove(to, from, n * size);
    }
}
/* One value of `n` bytes, a constant, through registers: the two places may
   overlap. gcc keeps the stores to a copy on the stack. */
typedef char zx_v16 __attribute__((vector_size(16)));
ZX_INLINE void zx_copy_one(void *to, const void *from, size_t n) {
    if (n > 64) {
        memmove(to, from, n);
        return;
    }
    const char *f = (const char *)from;
    char *t = (char *)to;
    size_t q = n / 16, r = n % 16, o = q * 16;
    zx_v16 a, b, c, d;
    uint64_t w;
    uint32_t x;
    uint16_t y;
    uint8_t z;
    if (q > 0) memcpy(&a, f, 16);
    if (q > 1) memcpy(&b, f + 16, 16);
    if (q > 2) memcpy(&c, f + 32, 16);
    if (q > 3) memcpy(&d, f + 48, 16);
    if (r & 8) memcpy(&w, f + o, 8);
    if (r & 4) memcpy(&x, f + o + (r & 8), 4);
    if (r & 2) memcpy(&y, f + o + (r & 12), 2);
    if (r & 1) memcpy(&z, f + o + (r & 14), 1);
    if (q > 0) memcpy(t, &a, 16);
    if (q > 1) memcpy(t + 16, &b, 16);
    if (q > 2) memcpy(t + 32, &c, 16);
    if (q > 3) memcpy(t + 48, &d, 16);
    if (r & 8) memcpy(t + o, &w, 8);
    if (r & 4) memcpy(t + o + (r & 8), &x, 4);
    if (r & 2) memcpy(t + o + (r & 12), &y, 2);
    if (r & 1) memcpy(t + o + (r & 14), &z, 1);
}
ZX_INLINE void zx_mem_set(void *to, uint8_t byte, uint64_t n, size_t size) {
    if (n != 0) {
        memset(to, byte, n * size);
    }
}

ZX_INLINE void zx_dyn_drop(zx_dyn d) {
    const zx_vt *vt = d.vt;
    vt->free(d.data);
}
ZX_INLINE void zx_fn_drop(zx_fn f) {
    if (f.own != NULL) {
        f.own->free(f.env);
    }
}
ZX_INLINE void zx_dyn_move(zx_dyn *d, uint8_t *to) {
    const zx_vt *vt = d->vt;
    d->data = vt->move(d->data, to);
}
ZX_INLINE void zx_fn_move(zx_fn *f, uint8_t *to) {
    if (f->own != NULL) {
        f->env = f->own->move(f->env, to);
    }
}

/* ------------------------------------------------------------- counts */

/* For `lib/core/count.zex`, which says what they do. With ZX_ONE_THREAD nothing
 * else can come in between (docs/ZIR.md, "Counts"). */
ZX_INLINE void zx_count_add(int64_t *p) {
#ifdef ZX_ONE_THREAD
    ++*p;
#else
    __atomic_fetch_add(p, 1, __ATOMIC_RELAXED);
#endif
}
ZX_INLINE bool zx_count_lose(int64_t *p) {
#ifdef ZX_ONE_THREAD
    return --*p == 0;
#else
    if (__atomic_fetch_sub(p, 1, __ATOMIC_RELEASE) != 1) {
        return false;
    }
    __atomic_thread_fence(__ATOMIC_ACQUIRE);
    return true;
#endif
}
ZX_INLINE bool zx_count_gain(int64_t *p) {
#ifdef ZX_ONE_THREAD
    *p += *p != 0;
    return *p != 0;
#else
    int64_t n = __atomic_load_n(p, __ATOMIC_RELAXED);
    while (n != 0) {
        if (__atomic_compare_exchange_n(p, &n, n + 1, true, __ATOMIC_ACQUIRE,
                                        __ATOMIC_RELAXED)) {
            return true;
        }
    }
    return false;
#endif
}

ZX_INLINE int64_t zx_count_change(int64_t *p, int64_t n) {
    return __atomic_add_fetch(p, n, __ATOMIC_ACQ_REL);
}
ZX_INLINE int64_t zx_count_read(int64_t *p) {
    return __atomic_load_n(p, __ATOMIC_ACQUIRE);
}

/* ------------------------------------------------------------ strings */

/* In `lib/alloc/text.zex`. */
void zx_text_end(uint8_t *block);
uint8_t *zx_text_copy(uint8_t *p, size_t n);

/* The bytes belong to something else (`borrowed` in `lib/alloc/text.zex`). */
#define ZX_LENT ((zx_block *)1)

ZX_INLINE zx_str zx_str_retain(zx_str s) {
    if ((uintptr_t)s.block > 1) {
        zx_count_add(&s.block->count);
    } else if (s.block == ZX_LENT) {
        s.block = (zx_block *)zx_text_copy((uint8_t *)s.ptr, (size_t)s.len);
        s.ptr = (const uint8_t *)(s.block + 1);
    }
    return s;
}

ZX_INLINE void zx_str_drop(zx_str s) {
    if ((uintptr_t)s.block > 1 && zx_count_lose(&s.block->count)) {
        zx_text_end((uint8_t *)s.block);
    }
}

/* `n` equal bytes; a few of them are compared without a call. */
ZX_INLINE bool zx_same(const uint8_t *p, const uint8_t *q, size_t n) {
    uint64_t a, b, c, d;
    if (n > 16) {
        return memcmp(p, q, n) == 0;
    }
    if (n >= 8) {
        memcpy(&a, p, 8);
        memcpy(&b, q, 8);
        memcpy(&c, p + (n - 8), 8);
        memcpy(&d, q + (n - 8), 8);
        return ((a ^ b) | (c ^ d)) == 0;
    }
    if (n >= 4) {
        uint32_t e, f, g, h;
        memcpy(&e, p, 4);
        memcpy(&f, q, 4);
        memcpy(&g, p + (n - 4), 4);
        memcpy(&h, q + (n - 4), 4);
        return ((e ^ f) | (g ^ h)) == 0;
    }
    return n == 0 || (p[0] == q[0] && p[n / 2] == q[n / 2] && p[n - 1] == q[n - 1]);
}
ZX_INLINE bool zx_str_eq(zx_str a, zx_str b) {
    return a.len == b.len && zx_same(a.ptr, b.ptr, (size_t)a.len);
}

/* ------------------------------------------------------ text of floats */

/* For `lib/alloc/text.zex` and `str.zex`, which say what they do. */
size_t zx_float_text(uint8_t *out, double v, bool is32, bool exp);
size_t zx_float_fixed(uint8_t *out, size_t room, double v, int64_t digits, bool exp);
double zx_parse_float(const uint8_t *p, size_t n);
float zx_parse_float32(const uint8_t *p, size_t n);

/* ---------------------------------------------------------------- std */

void zx_print(zx_str s);
void zx_eprint(zx_str s);
/* Writes out what was printed. When nobody reads it, the program ends. */
void zx_out_flush(void);
/* The same at the end of the program, whose exit code would be `code`: what it
 * is then. */
int32_t zx_out_end(int32_t code);
/* What the test that runs gives as its error. */
void zx_test_failed(zx_str msg);
/* Calls `f` and says whether it panicked; then `zx_caught` is the message, and
 * `zx_caught_free` ends with it. */
bool zx_catch(const zx_fn *f);
int8_t *zx_caught(int64_t *len);
/* Where it happened, or "". */
int8_t *zx_caught_at(int64_t *len);
void zx_caught_free(void);
/* The test that runs may leave regions behind. */
void zx_allow_kept(void);
/* Makes a directory of its own; what it is called goes to `to`. */
int32_t zx_temp_dir(uint8_t *to, size_t n);
/* Removes a directory with all that is in it. */
void zx_remove_tree(int8_t *path);
int64_t zx_steady_ns(void);
int64_t zx_now_ms(void);
void zx_sleep(int64_t ns);

/* For `lib/std/io.zex` and `env.zex`, which say what they do. An error is a
 * number of `errno` below zero. */
int32_t zx_open(int8_t *path, bool to_write);
void zx_close(int32_t file);
ptrdiff_t zx_read(int32_t file, uint8_t *to, size_t n);
int32_t zx_write(int32_t file, uint8_t *from, size_t n);
size_t zx_read_line(uint8_t *to, size_t n);
size_t zx_error_text(int32_t e, uint8_t *to, size_t n);
int32_t zx_arg_count(void);
int8_t *zx_arg(int32_t i);

/* ------------------------------------------------------------ integers */

/* Operations that can overflow give the result and whether they did. */
/* The division of 64 bits is slow on x86; clang tests for this by itself. */
#if defined(__x86_64__) && !defined(__clang__)
#define ZX_NARROW(T, a, b)                                                     \
    (sizeof(T) == 8 && !__builtin_constant_p(b) &&                             \
     (((uint64_t)(a) | (uint64_t)(b)) >> 32) == 0)
#else
#define ZX_NARROW(T, a, b) 0
#endif
#define ZX_INT_OPS(S, T, MIN, SIGNED)                                          \
    ZX_INLINE bool zx_div_##S(T a, T b, T *r) {                                \
        if (SIGNED && b == (T)-1) {                                            \
            return __builtin_sub_overflow((T)0, a, r);                         \
        }                                                                      \
        *r = ZX_NARROW(T, a, b) ? (T)((uint32_t)a / (uint32_t)b) : (T)(a / b); \
        return false;                                                          \
    }                                                                          \
    ZX_INLINE bool zx_rem_##S(T a, T b, T *r) {                                \
        if (SIGNED && b == (T)-1) {                                            \
            *r = 0;                                                            \
            return false;                                                      \
        }                                                                      \
        *r = ZX_NARROW(T, a, b) ? (T)((uint32_t)a % (uint32_t)b) : (T)(a % b); \
        return false;                                                          \
    }                                                                          \
    /* A test before has made sure that `n` is 0 .. bits - 1. The mask says what   \
     * happens without one, and costs nothing: machines do the same. */        \
    ZX_INLINE bool zx_shl_##S(T a, T n, T *r) {                                \
        n &= (T)(sizeof(T) * 8 - 1);                                           \
        *r = (T)((uint64_t)a << n);                                            \
        return (T)(*r >> n) != a;                                              \
    }                                                                          \
    ZX_INLINE T zx_shr_##S(T a, T n) {                                         \
        return (T)(a >> (n & (T)(sizeof(T) * 8 - 1)));                         \
    }                                                                          \
    ZX_INLINE T zx_min_##S(T a, T b) {                                         \
        return a < b ? a : b;                                                  \
    }                                                                          \
    ZX_INLINE T zx_max_##S(T a, T b) {                                         \
        return a > b ? a : b;                                                  \
    }                                                                          \
    /* `a` is known not to be the least number of its type. */                 \
    ZX_INLINE T zx_abs_##S(T a) {                                              \
        return (T)(SIGNED && a <= 0 ? (T)(0 - a) : a);                         \
    }                                                                          \
    ZX_INLINE T zx_pow_##S(T a, T n, const char *loc) {                             \
        return (T)zx_pow_impl(zx_wide_##S(a), zx_wide_##S(n), MIN,             \
                              SIGNED ? ~(uint64_t)MIN & ZX_MASK(T)             \
                                     : ZX_MASK(T),                             \
                              loc);                                            \
    }

#define ZX_MASK(T) (UINT64_MAX >> (64 - 8 * sizeof(T)))

/* A number of any integer type, for the operations that are not inlined. */
typedef struct zx_wide {
    bool neg;
    uint64_t mag;
} zx_wide;

#define ZX_WIDE_S(S, T)                                                        \
    ZX_INLINE zx_wide zx_wide_##S(T a) {                                       \
        return (zx_wide){a < 0, a < 0 ? 0 - (uint64_t)a : (uint64_t)a};        \
    }
#define ZX_WIDE_U(S, T)                                                        \
    ZX_INLINE zx_wide zx_wide_##S(T a) {                                       \
        return (zx_wide){false, a};                                            \
    }
ZX_WIDE_S(i8, int8_t)
ZX_WIDE_S(i16, int16_t)
ZX_WIDE_S(i32, int32_t)
ZX_WIDE_S(i64, int64_t)
ZX_WIDE_U(u8, uint8_t)
ZX_WIDE_U(u16, uint16_t)
ZX_WIDE_U(u32, uint32_t)
ZX_WIDE_U(u64, uint64_t)

/* `a` to the power `n`; `min` is the least value of the type and `max` its
 * greatest. */
int64_t zx_pow_impl(zx_wide a, zx_wide n, int64_t min, uint64_t max, const char *loc);
int64_t zx_range_len(zx_wide lo, zx_wide hi, bool incl, const char *loc);

ZX_INT_OPS(i8, int8_t, INT8_MIN, 1)
ZX_INT_OPS(i16, int16_t, INT16_MIN, 1)
ZX_INT_OPS(i32, int32_t, INT32_MIN, 1)
ZX_INT_OPS(i64, int64_t, INT64_MIN, 1)
ZX_INT_OPS(u8, uint8_t, 0, 0)
ZX_INT_OPS(u16, uint16_t, 0, 0)
ZX_INT_OPS(u32, uint32_t, 0, 0)
ZX_INT_OPS(u64, uint64_t, 0, 0)

#define ZX_SAT_S(S, T, MIN, MAX)                                               \
    ZX_INLINE T zx_satadd_##S(T a, T b) {                                      \
        T r;                                                                   \
        return __builtin_add_overflow(a, b, &r) ? (b < 0 ? MIN : MAX) : r;     \
    }                                                                          \
    ZX_INLINE T zx_satsub_##S(T a, T b) {                                      \
        T r;                                                                   \
        return __builtin_sub_overflow(a, b, &r) ? (b < 0 ? MAX : MIN) : r;     \
    }                                                                          \
    ZX_INLINE T zx_satmul_##S(T a, T b) {                                      \
        T r;                                                                   \
        return __builtin_mul_overflow(a, b, &r)                                \
                   ? ((a < 0) != (b < 0) ? MIN : MAX)                          \
                   : r;                                                        \
    }
#define ZX_SAT_U(S, T, MAX)                                                    \
    ZX_INLINE T zx_satadd_##S(T a, T b) {                                      \
        T r;                                                                   \
        return __builtin_add_overflow(a, b, &r) ? MAX : r;                     \
    }                                                                          \
    ZX_INLINE T zx_satsub_##S(T a, T b) {                                      \
        return a < b ? 0 : (T)(a - b);                                         \
    }                                                                          \
    ZX_INLINE T zx_satmul_##S(T a, T b) {                                      \
        T r;                                                                   \
        return __builtin_mul_overflow(a, b, &r) ? MAX : r;                     \
    }
ZX_SAT_S(i8, int8_t, INT8_MIN, INT8_MAX)
ZX_SAT_S(i16, int16_t, INT16_MIN, INT16_MAX)
ZX_SAT_S(i32, int32_t, INT32_MIN, INT32_MAX)
ZX_SAT_S(i64, int64_t, INT64_MIN, INT64_MAX)
ZX_SAT_U(u8, uint8_t, UINT8_MAX)
ZX_SAT_U(u16, uint16_t, UINT16_MAX)
ZX_SAT_U(u32, uint32_t, UINT32_MAX)
ZX_SAT_U(u64, uint64_t, UINT64_MAX)

/* Whether `v` is a Unicode scalar value. */
ZX_INLINE bool zx_is_char(zx_wide v) {
    return !v.neg && v.mag <= 0x10FFFF && !(v.mag >= 0xD800 && v.mag <= 0xDFFF);
}

/* ------------------------------------------------------------- floats */

ZX_INLINE int64_t zx_f64_to_int(double x, const char *loc) {
    if (isnan(x)) {
        zx_panic_at("cannot convert nan to int", loc);
    }
    /* Both bounds are exact: -2^63 and 2^63. */
    double t = trunc(x);
    if (!(t >= -9223372036854775808.0 && t < 9223372036854775808.0)) {
        zx_panic_at("integer overflow", loc);
    }
    return (int64_t)t;
}

/* ------------------------------------------------------------- hashing */

/* Chosen at random when the program starts and never written again
 * (LANGUAGE §37.4), so that nobody outside can make up keys which all have
 * one hash: two words for SipHash, and one of its own for the fast hash,
 * which would give away the others. */
extern uint64_t zx_hash_key[3];

/* One step of the fast hash, which is no defence against made-up keys. */
ZX_INLINE uint64_t zx_hash_mix(uint64_t h, uint64_t x) {
    __extension__ unsigned __int128 r = (unsigned __int128)(h ^ x) * 0x9E3779B97F4A7C15u;
    return (uint64_t)r ^ (uint64_t)(r >> 64);
}

/* -------------------------------------------------------------- cells */

/* `lent` counts the reads of the contents in progress; -1: being changed. */
ZX_NORETURN void zx_panic_cell(bool edit, int32_t lent, const char *loc);
ZX_INLINE void zx_cell_check_read(int32_t *lent, const char *loc) {
    if (ZX_UNLIKELY(*lent < 0)) {
        zx_panic_cell(false, *lent, loc);
    }
}
ZX_INLINE void zx_cell_check_edit(int32_t *lent, const char *loc) {
    if (ZX_UNLIKELY(*lent != 0)) {
        zx_panic_cell(true, *lent, loc);
    }
}
ZX_INLINE void zx_cell_begin_read(int32_t *lent, const char *loc) {
    zx_cell_check_read(lent, loc);
    *lent += 1;
}
ZX_INLINE void zx_cell_begin_edit(int32_t *lent, const char *loc) {
    zx_cell_check_edit(lent, loc);
    *lent = -1;
}

/* ------------------------------------------------------------- program */

/* Runs a program: `run` gives the exit code, 101 after a panic. */
int zx_main(int argc, char **argv, int32_t (*run)(void));

typedef struct {
    const char *module;
    const char *name;
    const char *loc;
    /* Why it is not to run, if it is not. */
    const char *skip;
    /* 0 when it passed, 1 after `zx_test_failed`. */
    int32_t (*run)(void);
} zx_test;

/* `main` of a program built for `zex test`. Its arguments: a file to say in
 * how far it is, and the numbers of the tests to run. */
typedef struct {
    /* Before a test, and after it: blocks of the process have no record. */
    void (*begin)(void);
    void (*leave)(void);
    /* What the statics own is of the process from here on. */
    int32_t (*keep)(void);
    /* Says what is left, if `tell`. */
    void (*end)(bool tell);
} zx_test_memory;

/* lib/alloc/region.zex */
void zx_test_begin(void);
void zx_test_leave(void);
void zx_test_end(bool tell);

int zx_test_main(int argc, char **argv, int32_t (*init)(void), const zx_test_memory *m,
                 const zx_test *tests);

#endif
