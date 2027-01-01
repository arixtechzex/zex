/* What `lib/` calls in zex_wait.c and zex_thread.c, and what the runtime itself uses. */
#ifndef ZEX_WAIT_H
#define ZEX_WAIT_H

#include "zex_ctx.h"

/* Queues of `std.sync`: `q` is a `zx_waitq`. */
void zx_wait_lock(uint8_t *q);
void zx_wait_unlock(uint8_t *q);
/* For a lock taken inside another: without `zx_shake`, since a task that yields while
 * holding the outer one leaves the others of its worker spinning on it forever. */
void zx_wait_unlock_in(uint8_t *q);
/* Others may use what is on the caller's stack until `zx_unpin` is called with the result, in
 * the same place: a group, and `with allocator(...)` with an allocator that is a variable. */
uint8_t *zx_pin(void);
void zx_unpin(uint8_t *by);
/* `q` is locked on entry and unlocked on return. The caller checks again what it
 * waits for, and calls `zx_wait_point` before that. `ns`: at most this long;
 * negative: no limit. False: time is up. */
bool zx_wait_sleep(uint8_t *q, int64_t ns);
/* Wakes up to `n` of the waiters. `q` is locked. */
void zx_wait_wake(uint8_t *q, int64_t n);
/* Wakes one. `q` isn't locked, but another queue may be: the thread isn't given up. */
void zx_wait_tell(uint8_t *q);

/* Waits for a time. */
void zx_wait_for(int64_t ns);
/* Whether the task was told to end or is past a deadline, even where nobody leaves. */
bool zx_wait_cancelled(void);
/* Makes a sleep and a wait for a file end early when they have to. */
void zx_wait_leaving(void);
/* Whether `zx_wait_point` would leave. */
bool zx_wait_leaves(void);

/* 0: it returned; 1: it panicked; 2: it was cancelled; 3: not yet,
 * because the waiter has to leave. */
int32_t zx_job_wait(uint8_t *job);
bool zx_job_is_done(uint8_t *job);
int64_t zx_job_id(uint8_t *job);
int8_t *zx_job_message(uint8_t *job, int64_t *len);
void zx_job_cancel(uint8_t *job);
/* The handle is gone. */
void zx_job_leave(uint8_t *job);

/* Tasks that end before something else does (spec §30.1). NULL: out of memory. */
uint8_t *zx_job_group(void);
/* An error of a task that nobody waits for. True: it is the first one, and
 * the others are told to end. */
bool zx_job_group_fail(uint8_t *g);
/* That error, for whoever started the group; once. */
void zx_job_group_keep(uint8_t *g, uint8_t *error);
uint8_t *zx_job_group_error(uint8_t *g);
/* Waits for all. 0: they ended; 1: one panicked; 3: the waiter has to leave. */
int32_t zx_job_group_wait(uint8_t *g);
/* Tells all to end and waits for them. */
void zx_job_group_stop(uint8_t *g);
/* The same, and lets go of the group. True: one panicked, and `zx_job_group_panic`
 * has to continue with that. */
bool zx_job_group_end(uint8_t *g);

/* Channels (zex_chan.c). The channel holds `cap` values of `size` bytes, which it
 * takes and returns as bytes. NULL: out of memory. */
uint8_t *zx_chan_new(int64_t cap, int64_t size);
/* Takes out what is left, one value at a time; false: nothing is. Then frees it. */
bool zx_chan_left(uint8_t *c, uint8_t *to);
void zx_chan_free(uint8_t *c);
/* Moves the value at `slot`. 1: moved; 2: the channel is closed, and nothing moved;
 * 3: the waiter has to leave, and nothing moved. */
int32_t zx_chan_send(uint8_t *c, uint8_t *slot);
int32_t zx_chan_recv(uint8_t *c, uint8_t *slot);
void zx_chan_close(uint8_t *c);
int64_t zx_chan_len(uint8_t *c);
bool zx_chan_closed(uint8_t *c);

/* One way for a `select` to continue: `on` is a channel or a job. `lib/` creates it. */
enum { ZX_ARM_RECV = 0, ZX_ARM_SEND = 1, ZX_ARM_WAIT = 2 };
typedef struct zx_arm {
    uint8_t *on, *slot;
    int32_t does;
    /* The value was moved. If not, the channel is closed. */
    bool moved;
} zx_arm;
/* Does whichever of the `n` arms can be done first, a random one if there are
 * several, and returns its number. `n`: none within `ns` (negative: no limit), or at
 * once if `waits` is false; in that case others run first if `ns` is negative (the
 * `else` of a `select`). -1: the waiter has to leave. */
int64_t zx_chan_select(uint8_t *arms, int64_t n, int64_t ns, bool waits);

/* Starts a thread, or a task, that calls the function value at `f` and owns it from
 * here on. `g`: its group, or NULL. `stack`: bytes of stack for the thread, if they are
 * enough to run anything. Returns NULL if the system refuses. */
uint8_t *zx_thread_start(uint8_t *f, uint8_t *g, int64_t stack);
uint8_t *zx_task_start(uint8_t *f, uint8_t *g);
void zx_task_yield(void);
int64_t zx_task_workers(void);

/* For the runtime. */
/* Where a worker sleeps and hears about files (zex_poll.c). */
typedef struct zx_poller {
#if defined(_WIN32)
    /* A completion port, and whether a poke is on its way to it (atomic). */
    void *port;
    int32_t poke;
#else
    int fd, poke;
#endif
    /* Tasks of this worker waiting for a file of this poller (atomic: a task that is away
     * changes it while another thread has the worker). */
    int32_t waits;
    /* Tasks of other workers that do so (atomic). */
    int32_t guests;
} zx_poller;
bool zx_poll_open(zx_poller *p);
void zx_poll_close(zx_poller *p);
/* Makes tasks ready whose file is, and returns after that, after a poke,
 * or at `until`. 0: at once. */
void zx_poll_wait(zx_poller *p, int64_t until);
void zx_poll_poke(zx_poller *p);
/* The worker's poller, for a task; NULL: the caller is a thread. */
zx_poller *zx_poller_here(void);
/* The file wait of the task `t`. */
zx_file_wait *zx_file_wait_of(struct zx_task *t);
/* From now on a task is suspended where a thread would block. */
void zx_poll_begin(void);
/* What a thread does instead, which may have a limit of its own. */
int32_t zx_ready_thread(const int32_t *fds, int n, int what, int64_t until);
void zx_group_add(uint8_t *g, zx_job *j);
void zx_group_drop(uint8_t *g, zx_job *j);
/* How many processors this program may use. */
int64_t zx_cpus(void);

/* The floating-point mode a program starts with: round to nearest, nothing flushed to
 * zero, no traps. Each thread the runtime creates starts with this: on Linux a new
 * thread inherits its creator's mode, and that may be a task whose C code changed it.
 * The flags that record what happened stay. Written only where it differs. */
static inline void zx_fp_default(void) {
#if defined(__aarch64__)
    uint64_t cr;
    __asm__ volatile("mrs %0, fpcr" : "=r"(cr));
    if (cr != 0) {
        __asm__ volatile("msr fpcr, %0" : : "r"((uint64_t)0));
    }
#elif defined(__x86_64__)
    uint32_t mx;
    uint16_t cw;
    __asm__ volatile("stmxcsr %0\n\tfnstcw %1" : "=m"(mx), "=m"(cw));
    if ((mx & ~0x3FU) != 0x1F80) {
        mx = 0x1F80 | (mx & 0x3F);
        __asm__ volatile("ldmxcsr %0" : : "m"(mx));
    }
    if (cw != 0x037F) {
        cw = 0x037F;
        __asm__ volatile("fldcw %0" : : "m"(cw));
    }
#endif
}
#if defined(_WIN32) && defined(ZX_RUNTIME)
/* For the files of the runtime that include this, some of pthread is ours. The locks and
 * conditions of winpthreads have memory that somebody has to free, which nobody does for the two in
 * a `zx_thread_rest`, and a limit of theirs is up to 16 ms late. Ours are one word, 0 at the
 * start. The threads of winpthreads take all memory of their stack at once and have no guard.
 *
 * Whoever signals holds the lock. Threads are joined at most once, and get only a size and
 * whether they are detached; each may call `pthread_exit`. */
void zx_w_mutex_lock(pthread_mutex_t *m);
void zx_w_mutex_unlock(pthread_mutex_t *m);
void zx_w_cond_signal(pthread_cond_t *c);
int zx_w_thread(pthread_t *t, const pthread_attr_t *a, void *(*f)(void *), void *arg);
void zx_w_thread_join(pthread_t t);
__attribute__((noreturn)) void zx_w_thread_exit(void);
/* Windows has its own guard. */
static inline int zx_w_no_guard(size_t n) { return (int)(n & 0); }
#undef PTHREAD_MUTEX_INITIALIZER
#undef PTHREAD_COND_INITIALIZER
#undef pthread_attr_setguardsize
#define PTHREAD_MUTEX_INITIALIZER 0
#define PTHREAD_COND_INITIALIZER 0
#define pthread_mutex_init(m, a) ((void)(*(m) = 0))
#define pthread_mutex_destroy(m) ((void)(m))
#define pthread_mutex_lock(m) zx_w_mutex_lock(m)
#define pthread_mutex_unlock(m) zx_w_mutex_unlock(m)
#define pthread_cond_init(c, a) ((void)(*(c) = 0))
#define pthread_cond_destroy(c) ((void)(c))
#define pthread_cond_signal(c) zx_w_cond_signal(c)
#define pthread_cond_wait(c, m) zx_cond_wait(c, m, ZX_NEVER)
#define pthread_attr_setguardsize(a, n) zx_w_no_guard(n)
#define pthread_create(t, a, f, arg) zx_w_thread(t, a, f, arg)
#define pthread_join(t, to) zx_w_thread_join(t)
#define pthread_exit(r) zx_w_thread_exit()
/* Only of the thread itself, when the program ends: its handle stays. */
#define pthread_detach(t) ((void)0)
#endif
void zx_cond_make(pthread_cond_t *c);
/* Until somebody signals, or `until`. The mutex is held. */
void zx_cond_wait(pthread_cond_t *c, pthread_mutex_t *m, int64_t until);

#endif
