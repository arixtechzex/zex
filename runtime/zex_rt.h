/* The C part of Zex programs.
 *
 * Included by generated code. Holds the scalar helpers, the layout of the values the
 * compiler knows about, panics and unwinding, and the thin layer over the operating
 * system. All names start with `zx_`. */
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

/* In a release build the whole program is one file: its functions are static, and a
 * frame's cleanup code goes into its landing pads. */
#ifdef ZX_RELEASE
#define ZX_FN static ZX_UNUSED
#define ZX_DATA static ZX_UNUSED
#define ZX_DATA_OF static ZX_UNUSED
#define ZX_CLEANUP static inline ZX_UNUSED __attribute__((always_inline))
#define ZX_CLEANUP_LARGE static ZX_UNUSED __attribute__((noinline))
/* Nothing else reaches what the result points to. In a debug build the allocator's
 * record does: it knows its blocks. */
#define ZX_FRESH __attribute__((malloc))
/* The call changes nothing, so a second identical one isn't needed. The C compiler
 * only sees that while they are calls. */
#define ZX_PURE __attribute__((pure, noinline))
/* gcc only inlines tiny functions unless they say `inline`. */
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

/* A parameter that is a borrow: nothing else reaches what a `mut` one points
 * to while the function runs, and nothing changes what a read one points to.
 * Both can be read. Only the parameters of named functions say so; nothing
 * else in generated code may. */
#if defined(__clang__) || defined(__GNUC__)
#define ZX_MUT(T, p) T p[restrict static 1]
#define ZX_REF(T, p) const T p[restrict static 1]
#else
#define ZX_MUT(T, p) T *p
#define ZX_REF(T, p) const T *p
#endif

/* Ends a program that reached a point it can't reach, which means a compiler bug.
 * Nothing is cleaned up, since nothing can be relied on any more. */
ZX_NORETURN void zx_unreachable(void);

/* The number of elements of a list, which the C compiler can't know anything about.
 * This is the only place where it is told something that no earlier test has shown.
 * `lib/alloc/list.zex` gives the reason (`count`), which doesn't rest on anything
 * the compiler found out about the program. A debug build checks. */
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

/* The same for the bytes of a `str` or `bytes`: no machine has an
 * address space of 2^60 bytes. */
static inline ZX_UNUSED __attribute__((always_inline)) int64_t zx_len(int64_t n) {
    return zx_count(n, (int64_t)1 << 60);
}

/* ------------------------------------------------------------- values */

/* The size and alignment the compiler assumes for a type. */
#define ZX_LAYOUT(T, size, align) \
    _Static_assert(sizeof(T) == (size) && _Alignof(T) == (align), "layout of " #T)

/* `void` as a field, an element or an argument. */
typedef struct zx_void {
} zx_void;
#define ZX_VOID ((zx_void){})
/* Where a pointer to a `void` points. */
static zx_void zx_nothing ZX_UNUSED;

/* `str` and `bytes`: `block` is NULL for constants, otherwise the counted
 * block that holds the bytes. */
typedef struct zx_block {
    int64_t count;
} zx_block;

typedef struct zx_str {
    const uint8_t *ptr;
    int64_t len;
    zx_block *block;
} zx_str;

/* A string as three parameters, and as three arguments. */
#define ZX_WORDS(p) const uint8_t *p##_ptr, int64_t p##_len, zx_block *p##_block
#define ZX_GIVE(s) (s).ptr, (s).len, (s).block
#define ZX_STR(s, n) ((zx_str){(const uint8_t *)(s), (n), NULL})

typedef void (*zx_code)(void);

/* The start of every vtable; the methods follow. `free` drops the data and frees its
 * block. `move` moves both to the allocator `to`. It is NULL if the program never
 * asks for that, and `zx_view_moved` for a view: an interface value only borrows
 * one, so there is nothing to move. */
typedef struct zx_vt {
    void (*free)(void *);
    uint8_t *(*move)(void *, uint8_t *to);
} zx_vt;

/* Stops the program: a compiler bug, as with `zx_unreachable`. */
ZX_NORETURN uint8_t *zx_view_moved(void *data, uint8_t *to);

/* A function value: `code` takes `env` first. `own` is for an owned environment; NULL
 * if the environment is in the frame that created it. */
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

/* The boundary to C (spec §23). `ZX_SYMBOL` gives a function the name
 * the linker knows. Between `ZX_FROM_C` and `ZX_BACK_TO_C` a panic
 * must not leave the function. */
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
/* The running thread's `errno`, looked up again on each call: a task may continue on
 * another thread after it was suspended, and `__errno_location` is `const` to a C
 * compiler. The runtime's files name `errno` only inside these two. */
int zx_errno(void);
void zx_set_errno(int e);

/* The decimal number that `s` begins with, after spaces and a sign: 0 if there is none, and the
 * nearest `int64_t` if it is too large. Like `strtoll`, which must not be used, nor `atoi`: the
 * headers of glibc 2.38 give them names that older systems don't have. */
static inline ZX_UNUSED int64_t zx_decimal(const char *s) {
    while (*s == ' ' || (*s >= '\t' && *s <= '\r')) {
        s++;
    }
    bool minus = *s == '-';
    s += minus || *s == '+';
    uint64_t most = (uint64_t)INT64_MAX + minus;
    uint64_t n = 0;
    for (; *s >= '0' && *s <= '9'; s++) {
        uint64_t digit = (uint64_t)(*s - '0');
        n = n > (most - digit) / 10 ? most : n * 10 + digit;
        if (n == most) {
            break; /* no further digit changes that */
        }
    }
    return (int64_t)(minus ? 0 - n : n);
}

void *zx_alloc(size_t size);
/* For `lib/alloc/block.zex`, which says what it does. */
void zx_still_used(int64_t blocks, int8_t *at);
/* `fails`: the running test fails because of it. */
void zx_report(int8_t *what, int64_t blocks, bool fails);
void zx_report_help(int8_t *help);
void zx_report_place(int64_t blocks, int64_t bytes, int8_t *at);
void zx_report_turn(bool on);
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
 * else can come in between, so plain arithmetic is enough. */
ZX_INLINE void zx_count_add(int64_t *p) {
#ifdef ZX_ONE_THREAD
    ++*p;
#else
    __atomic_fetch_add(p, 1, __ATOMIC_RELAXED);
#endif
}
/* Whoever takes the last count sees everything the others did before they gave up
 * theirs. ThreadSanitizer doesn't know fences, so it gets a load that says the same. */
#if defined(__SANITIZE_THREAD__)
#define ZX_LAST_ONE(p) ((void)__atomic_load_n(p, __ATOMIC_ACQUIRE))
#elif defined(__has_feature)
#if __has_feature(thread_sanitizer)
#define ZX_LAST_ONE(p) ((void)__atomic_load_n(p, __ATOMIC_ACQUIRE))
#endif
#endif
#ifndef ZX_LAST_ONE
#define ZX_LAST_ONE(p) __atomic_thread_fence(__ATOMIC_ACQUIRE)
#endif
ZX_INLINE bool zx_count_lose(int64_t *p) {
#ifdef ZX_ONE_THREAD
    return --*p == 0;
#else
    if (__atomic_fetch_sub(p, 1, __ATOMIC_RELEASE) != 1) {
        return false;
    }
    ZX_LAST_ONE(p);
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

/* `n` equal bytes; short ones are compared without a call. */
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
/* `%` of two `f64`, and of two `f32`: their remainder is an `f32` too. Not `fmod`, which needs
 * glibc 2.38 in a program that was built with the headers of 2.38. */
double zx_fmod(double x, double y);

/* `min` and `max` of floats: -0.0 is below 0.0, and with one NaN the other number is the result.
 * C leaves the sign of a zero open for `fmin` and `fmax`. */
#define ZX_FLOAT_ENDS(S, T)                                                    \
    ZX_INLINE T zx_min_##S(T a, T b) {                                         \
        return a < b || b != b ? a : b < a || a != a ? b : signbit(a) ? a : b; \
    }                                                                          \
    ZX_INLINE T zx_max_##S(T a, T b) {                                         \
        return a > b || b != b ? a : b > a || a != a ? b : signbit(a) ? b : a; \
    }
ZX_FLOAT_ENDS(f32, float)
ZX_FLOAT_ENDS(f64, double)
#undef ZX_FLOAT_ENDS
float zx_parse_float32(const uint8_t *p, size_t n);

/* ---------------------------------------------------------------- std */

void zx_print(zx_str s);
void zx_eprint(zx_str s);
/* Writes out what was printed. If nobody reads it, the program ends. */
void zx_out_flush(void);
/* The same for someone about to wait, unless somebody is printing right now. */
void zx_out_idle(void);
/* The same at the end of a program that would exit with `code`:
 * returns the exit code it gets. */
int32_t zx_out_end(int32_t code);
/* The parts of `zex_wait.c` that can leave the caller's frame. This one leaves the
 * frames up to `zx_wait_timeout`, or the whole task, when it is time to: every place
 * where a task can suspend calls it. */
void zx_wait_point(void);
/* Around a `drop` and a `defer` (compiler/zex_zir/src/tidy.rs): from `hold` on nobody is
 * told to leave from outside. Returns the previous state in one word: the limit, whose
 * address is even, and the flag. A panic needs no `free`: whoever catches it has its own. */
int64_t zx_ctx_hold(void);
void zx_ctx_free(int64_t was);
/* Calls `f`. 0: it returned; 1: time ran out; 2: something else ended it, and
 * `zx_wait_resume` has to continue with that. */
int32_t zx_wait_timeout(int64_t ns, const zx_fn *f);
/* Calls `f(arg)`, which is C code of the program, on the thread's stack. */
void zx_task_on_thread(void (*f)(void *), void *arg);
/* Calls `f` on a thread where it may block (`rt.blocking`). 0: it returned; 2:
 * something else is passing through. */
int32_t zx_wait_blocking(const zx_fn *f);
__attribute__((noreturn)) void zx_wait_resume(void);
/* Continues the panic of a task whose group has ended. */
__attribute__((noreturn)) void zx_job_group_panic(void);
/* What the running test returns as its error. */
void zx_test_failed(zx_str msg);
/* Calls `f` and returns whether it panicked. If so, `zx_caught` is the message,
 * valid until `zx_caught_free`. */
bool zx_catch(const zx_fn *f);
int8_t *zx_caught(int64_t *len);
/* Where it happened, or "". */
int8_t *zx_caught_at(int64_t *len);
void zx_caught_free(void);
/* The running test may leave regions behind. */
void zx_allow_kept(void);
/* Creates a new directory and writes its name to `to`. */
int32_t zx_temp_dir(uint8_t *to, size_t n);
/* Removes a directory with everything in it. */
void zx_remove_tree(int8_t *path);
int64_t zx_steady_ns(void);
int64_t zx_now_ms(void);
void zx_sleep(int64_t ns);

/* Files and sockets that aren't ready. As long as a program has no tasks, these wait
 * with `poll` and call in place; `zex_poll.c` puts its own functions here. */
enum { ZX_IN = 0, ZX_OUT = 1 };
/* With ZX_IN, for a listening socket: its waiter goes before the other tasks, since
 * the system lets only few connections wait and refuses the rest. */
#define ZX_FIRST 4
/* The waiter has to leave: `zx_leave_now`, after cleaning up whatever there is. */
#define ZX_LEAVES INT32_MIN
typedef struct zx_io_calls {
    uint32_t (*look)(int32_t fd, int what);
    int32_t (*ready)(const int32_t *fds, const uint32_t *seen, int n, int what, int64_t until);
    void (*forget)(int32_t fd);
    void (*conn)(int32_t fd, bool tcp);
    void (*dried)(int32_t fd, uint32_t seen);
    bool (*dry)(int32_t fd, uint32_t seen);
    void (*away)(void (*f)(void *), void *arg);
    void (*turn)(void);
    void (*leave)(void);
    bool (*stdin_turn)(bool on);
} zx_io_calls;
extern zx_io_calls zx_io;
/* Around anything that reads or changes the program's environment (std.env). */
void zx_env_lock(bool on);
/* A number to get before an attempt that may find the file not ready, and to pass to
 * the wait for it, so nothing that happens in between is lost. */
uint32_t zx_look(int32_t fd, int what);
/* Waits until it is worth trying again: 0; ZX_LEAVES; `-ETIMEDOUT` at `until`
 * (steady ns; INT64_MAX: never); another error if this file can't be waited for. */
int32_t zx_ready(int32_t fd, int what, uint32_t seen, int64_t until);
/* The same for `n` files, at most two: which one is ready first; negative: none. */
int32_t zx_ready_any(const int32_t *fds, const uint32_t *seen, int n, int what, int64_t until);
/* The descriptor is about to be closed, or belongs to a new file. */
void zx_forget(int32_t fd);
/* The new file `fd` is a connection: a task waiting to read from it may have its
 * stack put away (`pack` in zex_task.c). `tcp`: it is a TCP one, and only then does
 * `zx_dried` record anything (not on macOS, which doesn't report urgent data). */
void zx_conn(int32_t fd, bool tcp);
/* The connections from before there was a poller. */
void zx_conn_early(void (*f)(int32_t fd));
/* A read from a TCP connection got less than it asked for, after `zx_look` returned `seen`:
 * the system had no more at that point (epoll(7), kqueue EV_CLEAR). `zx_dry`: nothing has
 * come since, so another attempt now would find nothing. Always false without a poller. */
void zx_dried(int32_t fd, uint32_t seen);
bool zx_dry(int32_t fd, uint32_t seen);
/* `until` in the form `poll` takes. */
int zx_poll_ms(int64_t until);
/* Calls `f(arg)`, which may block, where no task has to wait for it. */
void zx_away(void (*f)(void *), void *arg);
/* Before an attempt: a task that always finds something to do lets others run. */
void zx_io_turn(void);
void zx_leave_now(void);
/* A pause of the caller, which may leave; false: there is no such thing here. */
bool zx_pause(int64_t ns);

/* For `lib/std/io.zex` and `env.zex`, which say what they do. An error is
 * a negative `errno` number. */
int32_t zx_open(int8_t *path, bool to_write);
void zx_close(int32_t file);
ptrdiff_t zx_read(int32_t file, uint8_t *to, size_t n);
int32_t zx_write(int32_t file, uint8_t *from, size_t n);
size_t zx_read_line(uint8_t *to, size_t n);
size_t zx_error_text(int32_t e, uint8_t *to, size_t n);
int32_t zx_arg_count(void);
int8_t *zx_arg(int32_t i);

/* ------------------------------------------------------------ integers */

/* Operations that can overflow return the result and whether they did. */
/* 64-bit division is slow on x86; clang tests for this by itself. */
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
    /* The exponent is an `int`, whatever the type of the number. */           \
    ZX_INLINE T zx_pow_##S(T a, int64_t n, const char *loc) {                  \
        return (T)zx_pow_impl(zx_wide_##S(a), zx_wide_i64(n), MIN,             \
                              SIGNED ? ~(uint64_t)MIN & ZX_MASK(T)             \
                                     : ZX_MASK(T),                             \
                              loc);                                            \
    }

#define ZX_MASK(T) (UINT64_MAX >> (64 - 8 * sizeof(T)))

/* A number of any integer type, for the operations that aren't inlined. */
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

/* `a` to the power `n`; `min` is the smallest value of the type
 * and `max` its largest. */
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

/* Chosen at random when the program starts and never written again (spec
 * §37.4), so that nobody outside can make up keys that all have the same
 * hash: two words for SipHash, and a separate one for the fast hash, which
 * would give away the others. */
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

/* Runs a program: `run` returns the exit code, 101 after a panic. */
int zx_main(int argc, char **argv, int32_t (*run)(void));

typedef struct {
    const char *module;
    const char *name;
    const char *loc;
    /* Why it is skipped, if it is. */
    const char *skip;
    /* 0 if it passed, 1 after `zx_test_failed`. */
    int32_t (*run)(void);
} zx_test;

/* `main` of a program built for `zex test`. Its arguments: a file to report progress
 * in, and the numbers of the tests to run. */
typedef struct {
    /* Before and after a test: blocks of the process aren't recorded. */
    void (*begin)(void);
    void (*leave)(void);
    /* What the statics own belongs to the process from here on. */
    int32_t (*keep)(void);
    /* Reports what is left, if `tell`. */
    void (*end)(bool tell);
} zx_test_memory;

/* lib/alloc/region.zex */
void zx_test_begin(void);
void zx_test_leave(void);
void zx_test_end(bool tell);

int zx_test_main(int argc, char **argv, int32_t (*init)(void), const zx_test_memory *m,
                 const zx_test *tests);

#endif
