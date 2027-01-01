/* Wait queues, how waiters leave early, and what tasks and threads
 * have in common. See zex_ctx.h.
 *
 * Whoever holds several locks took them in this order: a job, its group, the
 * context of a job, a worker. */
#if defined(__APPLE__)
#define _DARWIN_C_SOURCE
#else
#define _GNU_SOURCE
#endif

#define ZX_RUNTIME
#if defined(_WIN32)
#include "zex_win.h"
#endif
#include "zex_ctx.h"
#include "zex_rt.h"
#include "zex_wait.h"

#include <errno.h>
#if defined(_WIN32)
#include <process.h>
#else
#include <poll.h>
#endif
#include <sched.h>
#include <stdio.h>
#include <time.h>
#include <unistd.h>

zx_sched zx_tasks;

void zx_one_less(void) {
    if (__atomic_sub_fetch(&zx_active, 1, __ATOMIC_SEQ_CST) == 0) {
        /* Only once: while this ends the program, a spare thread may have counted itself for a
         * worker it didn't get (`find_worker`), and gets here too. It goes back to sleep. */
        static bool told;
        if (!__atomic_exchange_n(&told, true, __ATOMIC_RELAXED)) {
            zx_fatal("deadlock: all tasks are blocked");
        }
    }
}

void zx_lock(int32_t *l) {
    int spins = 0;
#if defined(_WIN32)
    int turns = 0;
#endif
    while (__atomic_exchange_n(l, 1, __ATOMIC_ACQUIRE) != 0) {
        /* Its holder may not be running at all. */
        while (__atomic_load_n(l, __ATOMIC_RELAXED) != 0) {
            if (++spins > 64) {
#if defined(_WIN32)
                /* `sched_yield` leaves the processor only to threads of the same priority or a
                 * higher one. The holder may have a lower one. */
                Sleep(++turns > 16);
#else
                sched_yield();
#endif
                spins = 0;
            }
        }
    }
}

#if defined(_WIN32)
int64_t zx_cpus(void) {
    DWORD_PTR ours, all;
    /* Both are 0 for a program on more than 64 of them, in groups. */
    if (GetProcessAffinityMask(GetCurrentProcess(), &ours, &all) && ours != 0 && ours != all) {
        return __builtin_popcountll(ours);
    }
    DWORD n = GetActiveProcessorCount(ALL_PROCESSOR_GROUPS);
    return n > 0 ? n : 1;
}

void zx_w_mutex_lock(pthread_mutex_t *m) { AcquireSRWLockExclusive((SRWLOCK *)m); }
void zx_w_mutex_unlock(pthread_mutex_t *m) { ReleaseSRWLockExclusive((SRWLOCK *)m); }
_Static_assert(sizeof(pthread_mutex_t) == sizeof(SRWLOCK), "a lock is one word");

/* What a thread waits with, made when it first waits. Only a timer of this kind is precise to
 * about 1 ms; NULL on Windows 10 before 1803, which has none. */
typedef struct waiting {
    HANDLE event, timer;
} waiting;
static DWORD waiting_slot;

static void WINAPI waiting_ends(void *p) {
    waiting *w = p;
    if (w != NULL) {
        CloseHandle(w->event);
        if (w->timer != NULL) {
            CloseHandle(w->timer);
        }
        HeapFree(GetProcessHeap(), 0, w);
    }
}

static void waiting_begins(void) { waiting_slot = FlsAlloc(waiting_ends); }

static waiting *waiting_here(void) {
    static pthread_once_t once = PTHREAD_ONCE_INIT;
    pthread_once(&once, waiting_begins);
    waiting *w = FlsGetValue(waiting_slot);
    if (w != NULL) {
        return w;
    }
    w = HeapAlloc(GetProcessHeap(), 0, sizeof *w);
    HANDLE e = w != NULL ? CreateEventW(NULL, FALSE, FALSE, NULL) : NULL;
    if (e == NULL || !FlsSetValue(waiting_slot, w)) {
        if (e != NULL) {
            CloseHandle(e);
        }
        if (w != NULL) {
            HeapFree(GetProcessHeap(), 0, w);
        }
        return NULL;
    }
    w->event = e;
    w->timer = CreateWaitableTimerExW(NULL, NULL, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                                      TIMER_ALL_ACCESS);
    return w;
}

/* A condition is the list of those who wait, each in its own frame, under the lock. */
typedef struct in_line {
    struct in_line *next;
    HANDLE event;
    bool told;
} in_line;

void zx_cond_make(pthread_cond_t *c) { *c = 0; }

void zx_w_cond_signal(pthread_cond_t *c) {
    in_line *l = (in_line *)*c;
    if (l != NULL) {
        *c = (pthread_cond_t)l->next;
        l->told = true;
        SetEvent(l->event);
    }
}

/* Until the event of `w`, or `until`. False: it wasn't the event. */
static bool wait_event(const waiting *w, int64_t until) {
    if (until == ZX_NEVER) {
        return WaitForSingleObject(w->event, INFINITE) == WAIT_OBJECT_0;
    }
    int64_t ns = until - zx_steady_ns();
    LARGE_INTEGER due = {.QuadPart = -((ns - 1) / 100 + 1)};
    if (ns > 0 && w->timer != NULL && SetWaitableTimer(w->timer, &due, 0, NULL, NULL, FALSE)) {
        HANDLE two[2] = {w->event, w->timer};
        return WaitForMultipleObjects(2, two, FALSE, INFINITE) == WAIT_OBJECT_0;
    }
    int64_t ms = ns > 0 ? (ns - 1) / 1000000 + 1 : 0;
    return WaitForSingleObject(w->event, ms < 1000000000 ? (DWORD)ms : 1000000000) ==
           WAIT_OBJECT_0;
}

/* It may return early, as with pthread: whoever waits looks again. */
void zx_cond_wait(pthread_cond_t *c, pthread_mutex_t *m, int64_t until) {
    const waiting *w = waiting_here();
    if (w == NULL) {
        /* There is no memory for an event: the caller asks again and again. */
        zx_w_mutex_unlock(m);
        Sleep(1);
        zx_w_mutex_lock(m);
        return;
    }
    in_line l = {(in_line *)*c, w->event, false};
    *c = (pthread_cond_t)&l;
    zx_w_mutex_unlock(m);
    bool heard = wait_event(w, until);
    zx_w_mutex_lock(m);
    if (l.told) {
        if (!heard) {
            /* Told just when time was up: the next wait isn't over because of that. */
            ResetEvent(w->event);
        }
        return;
    }
    in_line *before = (in_line *)*c;
    if (before == &l) {
        *c = (pthread_cond_t)l.next;
        return;
    }
    while (before->next != &l) {
        before = before->next;
    }
    before->next = l.next;
}

/* What a new thread runs. */
typedef struct thread_body {
    void *(*f)(void *);
    void *arg;
} thread_body;

static unsigned __stdcall thread_runs(void *p) {
    thread_body b = *(thread_body *)p;
    free(p);
    b.f(b.arg);
    return 0;
}

int zx_w_thread(pthread_t *t, const pthread_attr_t *a, void *(*f)(void *), void *arg) {
    size_t size = 0;
    int detached = PTHREAD_CREATE_JOINABLE;
    pthread_attr_getstacksize(a, &size);
    pthread_attr_getdetachstate(a, &detached);
    thread_body *b = malloc(sizeof *b);
    if (b == NULL) {
        return ENOMEM;
    }
    *b = (thread_body){f, arg};
    /* Of the C library, which has something to do for a thread at its start and end. */
    uintptr_t h = _beginthreadex(NULL, (unsigned)size, thread_runs, b,
                                 STACK_SIZE_PARAM_IS_A_RESERVATION, NULL);
    if (h == 0) {
        free(b);
        return EAGAIN;
    }
    if (detached == PTHREAD_CREATE_DETACHED) {
        CloseHandle((HANDLE)h);
        h = 0;
    }
    *t = h;
    return 0;
}

void zx_w_thread_join(pthread_t t) {
    WaitForSingleObject((HANDLE)t, INFINITE);
    CloseHandle((HANDLE)t);
}

void zx_w_thread_exit(void) { _endthreadex(0); }
#else
int64_t zx_cpus(void) {
#if defined(__linux__)
    cpu_set_t set;
    if (sched_getaffinity(0, sizeof set, &set) == 0 && CPU_COUNT(&set) > 0) {
        return CPU_COUNT(&set);
    }
#endif
    long n = sysconf(_SC_NPROCESSORS_ONLN);
    return n > 0 ? n : 1;
}

void zx_cond_make(pthread_cond_t *c) {
#if defined(__APPLE__)
    pthread_cond_init(c, NULL);
#else
    /* The same clock as `zx_steady_ns`. */
    pthread_condattr_t a;
    pthread_condattr_init(&a);
    pthread_condattr_setclock(&a, CLOCK_MONOTONIC);
    pthread_cond_init(c, &a);
    pthread_condattr_destroy(&a);
#endif
}

void zx_cond_wait(pthread_cond_t *c, pthread_mutex_t *m, int64_t until) {
    if (until == ZX_NEVER) {
        pthread_cond_wait(c, m);
        return;
    }
#if defined(__APPLE__)
    int64_t ns = until - zx_steady_ns();
    if (ns <= 0) {
        return;
    }
    struct timespec t = {.tv_sec = (time_t)(ns / 1000000000), .tv_nsec = (long)(ns % 1000000000)};
    pthread_cond_timedwait_relative_np(c, m, &t);
#else
    struct timespec t = {.tv_sec = (time_t)(until / 1000000000),
                         .tv_nsec = (long)(until % 1000000000)};
    pthread_cond_timedwait(c, m, &t);
#endif
}
#endif

/* ------------------------------------------------------------- resting */

zx_rest *zx_rest_begin(zx_thread_rest *s) {
    zx_rest_start(&s->r, zx_run_here()->task);
    s->told = false;
    if (s->r.task == NULL) {
        pthread_mutex_init(&s->mutex, NULL);
        zx_cond_make(&s->cond);
    }
    return &s->r;
}

/* A thread's wait is the `r` of a `zx_thread_rest`. */
static zx_thread_rest *of_thread(zx_rest *r) {
    return (zx_thread_rest *)(void *)((char *)r - offsetof(zx_thread_rest, r));
}

/* The first one to want it gets it. */
static bool take(zx_rest *r, int32_t is) {
    int32_t rests = ZX_RESTS;
    return __atomic_compare_exchange_n(&r->taken, &rests, is, false, __ATOMIC_ACQ_REL,
                                       __ATOMIC_ACQUIRE);
}

void zx_rest_wake(zx_rest *r) {
    if (r->task != NULL) {
        zx_tasks.wake(r->task);
        return;
    }
    zx_thread_rest *s = of_thread(r);
    pthread_mutex_lock(&s->mutex);
    s->told = true;
    /* It isn't counted while it waits without a limit. */
    if (r->timer != 0) {
        zx_one_more();
    }
    pthread_cond_signal(&s->cond);
    pthread_mutex_unlock(&s->mutex);
}

static void thread_rests(zx_rest *r) {
    zx_thread_rest *s = of_thread(r);
    if (r->until == ZX_NEVER) {
        void (*f)(void) = __atomic_load_n(&zx_tasks.give_up, __ATOMIC_ACQUIRE);
        if (f != NULL) {
            f();
        }
    }
    pthread_mutex_lock(&s->mutex);
    if (!s->told && r->until == ZX_NEVER && zx_run_here()->counted) {
        r->timer = 1;
        zx_one_less();
    }
    while (!s->told) {
        zx_cond_wait(&s->cond, &s->mutex, r->until);
        /* If somebody else has it, they will tell us. */
        if (!s->told && r->until != ZX_NEVER && zx_steady_ns() >= r->until &&
            take(r, ZX_LATE)) {
            break;
        }
        if (!s->told && __atomic_load_n(&r->taken, __ATOMIC_ACQUIRE) != ZX_RESTS) {
            r->until = ZX_NEVER;
        }
    }
    pthread_mutex_unlock(&s->mutex);
}

/* `main` is done: all tasks end. */
bool zx_ends;

/* Whether the whole task has to end. */
static bool stopped(const zx_run *run) {
    return __atomic_load_n(&run->cancelled, __ATOMIC_ACQUIRE) ||
           (run->task != NULL && run->id != 0 && __atomic_load_n(&zx_ends, __ATOMIC_ACQUIRE));
}

int32_t zx_rest_here(zx_rest *r, int64_t until, bool firm) {
    zx_run *run = zx_run_here();
    int64_t limit = until;
    bool listed = false;
    if (!firm) {
        for (const zx_scope *s = run->scope; s != run->floor; s = s->outer) {
            limit = s->until < limit ? s->until : limit;
        }
        if (!run->shut && run->id != 0) {
            zx_lock(&run->lock);
            if (stopped(run)) {
                if (take(r, ZX_LEAVE)) {
                    zx_unlock(&run->lock);
                    return ZX_LEAVE;
                }
                /* Somebody woke it, and that wake has to arrive. */
            } else {
                run->rest = r;
                listed = true;
            }
            zx_unlock(&run->lock);
        }
    }
    r->until = limit;
    if (r->task != NULL) {
        zx_tasks.park(r);
    } else {
        thread_rests(r);
    }
    if (listed) {
        zx_lock(&run->lock);
        run->rest = NULL;
        zx_unlock(&run->lock);
    }
    int32_t how = __atomic_load_n(&r->taken, __ATOMIC_ACQUIRE);
    return how == ZX_LATE && limit < until ? ZX_LEAVE : how;
}

void zx_wait_add(zx_waitq *q, zx_waiter *w, zx_rest *r, int32_t is) {
    w->rest = r;
    w->is = is;
    w->in = true;
    w->next = NULL;
    w->prev = q->last;
    if (q->last != NULL) {
        q->last->next = w;
    } else {
        q->first = w;
    }
    q->last = w;
}

void zx_wait_unlink(zx_waitq *q, zx_waiter *w) {
    if (!w->in) {
        return;
    }
    w->in = false;
    if (w->prev != NULL) {
        w->prev->next = w->next;
    } else {
        q->first = w->next;
    }
    if (w->next != NULL) {
        w->next->prev = w->prev;
    } else {
        q->last = w->prev;
    }
}

zx_waiter *zx_wait_claim(zx_waitq *q) {
    for (;;) {
        zx_waiter *w = q->first;
        if (w == NULL) {
            return NULL;
        }
        /* The frame of `w` still exists: whoever waits in it takes the lock of `q` before
         * continuing, unless it was this claim that woke them. */
        zx_wait_unlink(q, w);
        if (take(w->rest, w->is)) {
            return w;
        }
    }
}

int32_t zx_wait_in(zx_waitq *q, int64_t until, bool firm) {
    zx_thread_rest s;
    zx_waiter w;
    zx_rest *r = zx_rest_begin(&s);
    zx_wait_add(q, &w, r, 1);
    zx_unlock(&q->lock);
    int32_t how = zx_rest_here(r, until, firm);
    if (how <= 0) {
        zx_lock(&q->lock);
        zx_wait_unlink(q, &w);
        zx_unlock(&q->lock);
    }
    return how;
}

void zx_wait_lock(uint8_t *q) {
    zx_lock(&((zx_waitq *)(void *)q)->lock);
}

void zx_wait_unlock(uint8_t *q) {
    zx_unlock(&((zx_waitq *)(void *)q)->lock);
    zx_shake();
}

void zx_wait_unlock_in(uint8_t *q) { zx_unlock(&((zx_waitq *)(void *)q)->lock); }

uint8_t *zx_pin(void) {
    zx_run *run = zx_run_here();
    run->pins += 1;
    return (uint8_t *)run;
}

void zx_unpin(uint8_t *by) {
    zx_run *run = zx_run_here();
    if (by != (uint8_t *)run || run->pins < 1) {
        zx_fatal("internal error: another task ends a group or `with allocator`");
    }
    run->pins -= 1;
}

/* From now on; a time past the end of the clock is no limit. */
static int64_t after(int64_t ns) {
    int64_t now = zx_steady_ns(), at;
    return __builtin_add_overflow(now, ns > 0 ? ns : 0, &at) ? ZX_NEVER : at;
}

bool zx_wait_sleep(uint8_t *q, int64_t ns) {
    return zx_wait_in((zx_waitq *)(void *)q, ns < 0 ? ZX_NEVER : after(ns), false) != ZX_LATE;
}

static void wake_all(zx_waitq *q) {
    zx_waiter *w;
    while ((w = zx_wait_claim(q)) != NULL) {
        zx_rest_wake(w->rest);
    }
}

void zx_wait_wake(uint8_t *q, int64_t n) {
    zx_waiter *w;
    for (; n > 0 && (w = zx_wait_claim((zx_waitq *)(void *)q)) != NULL; n -= 1) {
        zx_rest_wake(w->rest);
    }
}

void zx_wait_tell(uint8_t *q) {
    zx_lock(&((zx_waitq *)(void *)q)->lock);
    zx_wait_wake(q, 1);
    zx_unlock(&((zx_waitq *)(void *)q)->lock);
}

void zx_wait_for(int64_t ns) {
    zx_thread_rest s;
    zx_rest_here(zx_rest_begin(&s), after(ns), false);
}

/* ------------------------------------------------------- leaving early */

/* The outermost reason to leave; NULL: none. */
static void *why_leave(zx_run *run) {
    if (!run->shut && stopped(run)) {
        return run;
    }
    void *why = NULL;
    if (run->scope != run->floor) {
        int64_t now = zx_steady_ns();
        for (zx_scope *s = run->scope; s != run->floor; s = s->outer) {
            why = s->until <= now ? s : why;
        }
    }
    return why;
}

/* Called before each lock that is taken, so the common case is checked first: nobody
 * cancelled the task, the program isn't ending, and there is no time limit. Whatever
 * `why_leave` can find sets one of the three. */
void zx_wait_point(void) {
    zx_run *run = zx_run_here();
    if (ZX_LIKELY(!__atomic_load_n(&run->cancelled, __ATOMIC_ACQUIRE) &&
                  !__atomic_load_n(&zx_ends, __ATOMIC_ACQUIRE) && run->scope == run->floor)) {
        return;
    }
    void *why = why_leave(run);
    if (ZX_UNLIKELY(why != NULL)) {
        run->leaving = why;
        zx_leave();
    }
}

bool zx_wait_cancelled(void) {
    zx_run *run = zx_run_here();
    return stopped(run) || why_leave(run) != NULL;
}

bool zx_wait_leaves(void) {
    return why_leave(zx_run_here()) != NULL;
}

void zx_sleep_here(int64_t ns) {
    zx_wait_point();
    zx_wait_for(ns);
    zx_wait_point();
}

int32_t zx_ready_thread(const int32_t *fds, int n, int what, int64_t until) {
    zx_run *run = zx_run_here();
    int64_t limit = until;
    for (const zx_scope *s = run->scope; s != run->floor; s = s->outer) {
        limit = s->until < limit ? s->until : limit;
    }
    struct pollfd p[2];
    for (int i = 0; i < n; i += 1) {
        p[i] = (struct pollfd){.fd = fds[i], .events = what == ZX_OUT ? POLLOUT : POLLIN};
    }
    zx_out_idle();
    for (;;) {
        if (!run->shut && stopped(run)) {
            return ZX_LEAVES;
        }
        int ms = zx_poll_ms(limit);
        /* Nobody can wake it when it is told to end: the task of `rt.blocking`, or a thread
         * of `thread.scope`. A thread that belongs to no scope is never told. */
        bool told = run->away || (run->id != 0 && ((zx_job *)(void *)run)->group != NULL);
        ms = told && (ms < 0 || ms > 50) ? 50 : ms;
        int r = poll(p, (nfds_t)n, ms);
        if (r > 0) {
            return 0;
        }
        if (r < 0 && zx_errno() != EINTR && zx_errno() != EAGAIN) {
            return -zx_errno();
        }
        if (limit != ZX_NEVER && zx_steady_ns() >= limit) {
            return limit < until ? ZX_LEAVES : -ETIMEDOUT;
        }
    }
}

static int32_t ready_thread(const int32_t *fds, const uint32_t *seen, int n, int what,
                            int64_t until) {
    (void)seen;
    return zx_ready_thread(fds, n, what, until);
}

static void call_fn(void *arg) {
    const zx_fn *f = arg;
    ((void (*)(void *))f->code)(f->env);
}

/* From here on a sleep and a wait for a file end early when they have to. Without a
 * limit, and without anyone who can be told to end, they don't need to check. */
void zx_wait_leaving(void) {
    __atomic_store_n(&zx_sleeper, zx_sleep_here, __ATOMIC_RELAXED);
    if (__atomic_load_n(&zx_io.ready, __ATOMIC_ACQUIRE) == NULL) {
        /* Doesn't overwrite what `zx_poll_begin` puts there. */
        int32_t (*none)(const int32_t *, const uint32_t *, int, int, int64_t) = NULL;
        __atomic_store_n(&zx_io.leave, zx_wait_point, __ATOMIC_RELEASE);
        __atomic_compare_exchange_n(&zx_io.ready, &none, ready_thread, false, __ATOMIC_ACQ_REL,
                                    __ATOMIC_ACQUIRE);
    }
}

int32_t zx_wait_timeout(int64_t ns, const zx_fn *f) {
    zx_run *run = zx_run_here();
    /* During a cleanup: why the frames above it are being left. */
    void *was = run->leaving;
    zx_scope s = {.outer = run->scope, .until = after(ns)};
    run->scope = &s;
    zx_wait_leaving();
    bool ended = zx_pass_in(call_fn, (void *)(uintptr_t)f);
    run->scope = s.outer;
    if (ended) {
        return 0;
    }
    if (run->leaving == &s) {
        run->leaving = was;
        return 1;
    }
    return 2;
}

int32_t zx_wait_blocking(const zx_fn *f) {
    zx_run *run = zx_run_here();
    if (run->task != NULL) {
        return zx_tasks.blocking(f);
    }
    call_fn((void *)(uintptr_t)f);
    return 0;
}

void zx_wait_resume(void) {
    zx_leave();
}

/* ---------------------------------------------------------------- jobs */

zx_job *zx_job_new(const zx_fn *f, size_t size) {
    static int64_t numbers;
    zx_job *j = calloc(1, size);
    if (j == NULL) {
        return NULL;
    }
    j->code = f->code;
    j->env = f->env;
    j->own = f->own;
    j->r.id = __atomic_add_fetch(&numbers, 1, __ATOMIC_RELAXED);
    j->r.quiet = true;
    j->r.counted = true;
    return j;
}

static void call_body(void *arg) {
    zx_job *j = arg;
    ((void (*)(void *))j->code)(j->env);
}

static void end_body(void *arg) {
    zx_job *j = arg;
    zx_fn_drop((zx_fn){j->code, j->env, j->own});
}

void zx_job_run(zx_job *j) {
    if (stopped(&j->r)) {
        /* Before it started. */
        j->ended_early = true;
    } else if (!zx_catch_in(call_body, j)) {
        j->ended_early = j->r.leaving == &j->r;
        j->panicked = !j->ended_early;
        j->r.leaving = NULL;
    }
    char *msg = j->r.msg;
    int64_t len = j->r.msg_len;
    const char *loc = j->r.loc;
    j->r.msg = NULL;
    /* What the body holds is dropped before anyone hears that the job is done, and nothing
     * stops that. The first panic is the one to report. */
    j->r.shut = true;
    if (!zx_catch_in(end_body, j) && !j->panicked) {
        j->panicked = true;
    } else {
        free(j->r.msg);
        j->r.msg = msg;
        j->r.msg_len = len;
        j->r.loc = loc;
    }
}

/* Nobody waited for the job that panicked. */
static void say_panic(const char *msg, int64_t len, const char *loc) {
#if defined(_WIN32)
    const char *at = loc != NULL && loc[0] != '\0' ? "\n  at " : "";
    loc = at[0] != '\0' ? loc : "";
    size_t room = (size_t)len + strlen(loc) + 32, n = 0;
    char *b = malloc(room);
    if (b == NULL) {
        return;
    }
    n = (size_t)snprintf(b, room, "panic: ");
    memcpy(b + n, len > 0 ? msg : "", (size_t)len);
    n += (size_t)len;
    n += (size_t)snprintf(b + n, room - n, "%s%s\n", at, loc);
#else
    char *b = NULL;
    size_t n = 0;
    FILE *f = open_memstream(&b, &n);
    if (f == NULL) {
        return;
    }
    fputs("panic: ", f);
    if (len > 0) {
        fwrite(msg, 1, (size_t)len, f);
    }
    if (loc != NULL && loc[0] != '\0') {
        fprintf(f, "\n  at %s", loc);
    }
    fputc('\n', f);
    fclose(f);
#endif
    fflush(stdout);
    /* In one piece, since others may be printing too. */
    fwrite(b, 1, n, stderr);
    fflush(stderr);
    free(b);
}

static void free_job(zx_job *j) {
    if (j->panicked && !__atomic_load_n(&j->told, __ATOMIC_ACQUIRE)) {
        say_panic(j->r.msg, j->r.msg_len, j->r.loc);
    }
    if (j->group != NULL) {
        zx_group_drop((uint8_t *)j->group, NULL);
    }
    free(j->r.msg);
    free(j);
}

/* ---------------------------------------------------------------- groups */

typedef struct zx_group {
    /* Guards everything except `owners`. Whoever started the group waits in it. */
    zx_waitq q;
    /* Those that aren't done, and those that panicked and whose handle may still be
     * asked about it: `over` says which. */
    zx_job *first;
    int64_t live;
    /* A task returned an error that nobody waits for, and the error itself. */
    bool error;
    uint8_t *kept;
    bool panicked;
    /* New ones are told to end at once. */
    bool stopping;
    /* The block of the group is over: nobody will ask its tasks any more. */
    bool closing;
    char *msg;
    int64_t msg_len;
    const char *loc;
    int64_t owners;
    /* Who started it, whose stack is pinned until it ends. */
    uint8_t *by;
} zx_group;

uint8_t *zx_job_group(void) {
    zx_group *g = calloc(1, sizeof *g);
    if (g != NULL) {
        g->owners = 1;
        g->by = zx_pin();
    }
    return (uint8_t *)g;
}

void zx_group_add(uint8_t *group, zx_job *j) {
    zx_group *g = (zx_group *)(void *)group;
    __atomic_add_fetch(&g->owners, 1, __ATOMIC_RELAXED);
    zx_lock(&g->q.lock);
    j->group = g;
    j->group_next = g->first;
    if (g->first != NULL) {
        g->first->group_prev = j;
    }
    g->first = j;
    g->live += 1;
    j->r.cancelled = g->stopping;
    zx_unlock(&g->q.lock);
}

/* `j` stays in the group for `zx_group_drop`, but not in its list. */
static void off_list(zx_group *g, zx_job *j) {
    if (j->group_prev != NULL) {
        j->group_prev->group_next = j->group_next;
    } else if (g->first == j) {
        g->first = j->group_next;
    } else {
        return;
    }
    if (j->group_next != NULL) {
        j->group_next->group_prev = j->group_prev;
    }
    j->group_next = j->group_prev = NULL;
}

/* One owner less. `j`: it couldn't be started. */
void zx_group_drop(uint8_t *group, zx_job *j) {
    zx_group *g = (zx_group *)(void *)group;
    if (j != NULL) {
        zx_lock(&g->q.lock);
        off_list(g, j);
        g->live -= 1;
        zx_unlock(&g->q.lock);
    }
    if (__atomic_sub_fetch(&g->owners, 1, __ATOMIC_ACQ_REL) == 0) {
        free(g->msg);
        free(g);
    }
}

void zx_job_stop(zx_job *j) {
    zx_lock(&j->r.lock);
    __atomic_store_n(&j->r.cancelled, true, __ATOMIC_RELEASE);
    /* It exists as long as the lock is held: see `zx_rest_here`. For a file wait it is in
     * the task (`zx_file_wait`), not in its frame. */
    zx_rest *r = j->r.rest;
    if (r != NULL && take(r, ZX_LEAVE)) {
        zx_rest_wake(r);
    }
    zx_unlock(&j->r.lock);
}

/* The group is locked, here and in the next two. */
static void stop_others(zx_group *g, const zx_job *but) {
    g->stopping = true;
    for (zx_job *j = g->first; j != NULL; j = j->group_next) {
        if (j != but) {
            zx_job_stop(j);
        }
    }
}

/* `j` panicked and nobody will ask about it, so the group has to report it. `j`
 * leaves the list. It may not be locked (`group_wait`): as soon as `told` is set its
 * handle can free it, so that is the last thing done to it. */
static void group_takes(zx_group *g, zx_job *j) {
    off_list(g, j);
    if (!g->panicked) {
        g->panicked = true;
        g->msg = malloc((size_t)j->r.msg_len + 1);
        if (g->msg != NULL && j->r.msg_len > 0) {
            memcpy(g->msg, j->r.msg, (size_t)j->r.msg_len);
            g->msg_len = j->r.msg_len;
        }
        g->loc = j->r.loc;
        stop_others(g, j);
    }
    __atomic_store_n(&j->told, true, __ATOMIC_RELEASE);
}

/* `j` is done; it is locked as well. */
static void group_hears(zx_group *g, zx_job *j) {
    zx_lock(&g->q.lock);
    g->live -= 1;
    bool bad = j->panicked && !j->told;
    if (bad && (j->alone || g->closing)) {
        group_takes(g, j);
        bad = false;
    }
    if (bad) {
        j->over = true;
    } else {
        off_list(g, j);
    }
    if (g->live == 0 && g->closing) {
        wake_all(&g->q);
    }
    zx_unlock(&g->q.lock);
}

bool zx_job_group_fail(uint8_t *group) {
    zx_group *g = (zx_group *)(void *)group;
    zx_run *run = zx_run_here();
    zx_lock(&g->q.lock);
    bool first = !g->error;
    g->error = true;
    if (first) {
        stop_others(g, (zx_job *)(void *)run);
    }
    zx_unlock(&g->q.lock);
    return first;
}

/* The error itself, for the program: called by the task that `zx_job_group_fail` told to. */
void zx_job_group_keep(uint8_t *group, uint8_t *error) {
    zx_group *g = (zx_group *)(void *)group;
    zx_lock(&g->q.lock);
    g->kept = error;
    zx_unlock(&g->q.lock);
}

uint8_t *zx_job_group_error(uint8_t *group) {
    zx_group *g = (zx_group *)(void *)group;
    zx_lock(&g->q.lock);
    uint8_t *kept = g->kept;
    g->kept = NULL;
    zx_unlock(&g->q.lock);
    return kept;
}

static int32_t group_wait(zx_group *g, bool firm) {
    zx_lock(&g->q.lock);
    g->closing = true;
    /* A handle may still be somewhere else. It can report the panic a second time. */
    for (zx_job *j = g->first, *next; j != NULL; j = next) {
        next = j->group_next;
        if (j->over) {
            group_takes(g, j);
        }
    }
    while (g->live > 0) {
        if (zx_wait_in(&g->q, ZX_NEVER, firm) == ZX_LEAVE) {
            return 3;
        }
        zx_lock(&g->q.lock);
    }
    bool bad = g->panicked;
    zx_unlock(&g->q.lock);
    return bad ? 1 : 0;
}

int32_t zx_job_group_wait(uint8_t *group) {
    return group_wait((zx_group *)(void *)group, false);
}

void zx_job_group_stop(uint8_t *group) {
    zx_group *g = (zx_group *)(void *)group;
    zx_lock(&g->q.lock);
    stop_others(g, NULL);
    zx_unlock(&g->q.lock);
    group_wait(g, true);
}

bool zx_job_group_end(uint8_t *group) {
    zx_job_group_stop(group);
    zx_group *g = (zx_group *)(void *)group;
    bool bad = group_wait(g, true) != 0;
    /* All its tasks are done: nobody uses the stack of whoever started it any more. */
    zx_unpin(g->by);
    char *msg = g->msg;
    int64_t len = g->msg_len;
    const char *loc = g->loc;
    if (bad && zx_run_here()->panicking) {
        /* Something else is ending what runs here. */
        say_panic(msg, len, loc);
        bad = false;
    } else if (bad) {
        g->msg = NULL;
    }
    zx_group_drop(group, NULL);
    if (bad) {
        /* Last: before that another task may run here. */
        zx_run *run = zx_run_here();
        run->left_msg = msg;
        run->left_len = len;
        run->left_loc = loc;
    }
    return bad;
}

void zx_job_group_panic(void) {
    zx_run *run = zx_run_here();
    char *msg = run->left_msg;
    int64_t len = run->left_len;
    const char *loc = run->left_loc;
    run->left_msg = NULL;
    run->left_len = 0;
    run->left_loc = NULL;
    zx_str s = {NULL, 0, NULL};
    if (len > 0) {
        s.block = (zx_block *)(void *)zx_text_copy((uint8_t *)msg, (size_t)len);
        s.ptr = (const uint8_t *)(s.block + 1);
        s.len = len;
    }
    free(msg);
    zx_panic(s, loc != NULL ? loc : "");
}

/* ------------------------------------------------------- the end of a job */

void zx_job_end(zx_job *j) {
    zx_lock(&j->waiters.lock);
    __atomic_store_n(&j->done, true, __ATOMIC_RELEASE);
    wake_all(&j->waiters);
    if (j->group != NULL) {
        group_hears(j->group, j);
    }
    bool alone = j->alone;
    zx_unlock(&j->waiters.lock);
    if (alone) {
        free_job(j);
    }
}

/* The handle has been told of the panic, or is gone. `j` is locked. */
static void handle_is_done(zx_job *j, bool told) {
    if (!j->done || !j->panicked) {
        /* `zx_job_end` takes the lock of `j` before it looks. */
        if (told) {
            __atomic_store_n(&j->told, true, __ATOMIC_RELAXED);
        }
        return;
    }
    /* Once a job is over, the group sets it without the lock of `j`. */
    if (__atomic_load_n(&j->told, __ATOMIC_ACQUIRE)) {
        return;
    }
    if (j->group != NULL) {
        zx_group *g = j->group;
        zx_lock(&g->q.lock);
        if (!j->told && !told) {
            group_takes(g, j);
        }
        off_list(g, j);
        zx_unlock(&g->q.lock);
    }
    if (told) {
        __atomic_store_n(&j->told, true, __ATOMIC_RELEASE);
    }
}

int32_t zx_job_wait(uint8_t *job) {
    zx_job *j = (zx_job *)(void *)job;
    zx_lock(&j->waiters.lock);
    while (!j->done) {
        if (zx_wait_in(&j->waiters, ZX_NEVER, false) == ZX_LEAVE) {
            return 3;
        }
        zx_lock(&j->waiters.lock);
    }
    handle_is_done(j, true);
    zx_unlock(&j->waiters.lock);
    return j->panicked ? 1 : j->ended_early ? 2 : 0;
}

bool zx_job_is_done(uint8_t *job) {
    return __atomic_load_n(&((zx_job *)(void *)job)->done, __ATOMIC_ACQUIRE);
}

int64_t zx_job_id(uint8_t *job) {
    return ((zx_job *)(void *)job)->r.id;
}

int8_t *zx_job_message(uint8_t *job, int64_t *len) {
    zx_job *j = (zx_job *)(void *)job;
    *len = j->r.msg_len;
    return (int8_t *)j->r.msg;
}

void zx_job_cancel(uint8_t *job) {
    zx_job_stop((zx_job *)(void *)job);
}

void zx_job_leave(uint8_t *job) {
    zx_job *j = (zx_job *)(void *)job;
    zx_lock(&j->waiters.lock);
    j->alone = true;
    handle_is_done(j, false);
    bool done = j->done;
    zx_unlock(&j->waiters.lock);
    if (done) {
        free_job(j);
    }
}
