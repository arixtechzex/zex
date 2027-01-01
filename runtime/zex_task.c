/* Tasks: their stacks, and who runs when. */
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
#include "zex_switch.h"
#include "zex_wait.h"

#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <fcntl.h>
#include <stdio.h>
#if !defined(_WIN32)
#include <sys/mman.h>
#endif
#include <time.h>
#include <unistd.h>
#if !defined(__APPLE__) && !defined(_WIN32)
#include <sys/syscall.h>
#endif
#if defined(__GLIBC__)
#include <malloc.h>
#endif

/* The sanitizers have to be told about every change of stack. */
#if defined(__has_feature)
#if __has_feature(address_sanitizer)
#define FOR_ASAN 1
#endif
#if __has_feature(thread_sanitizer)
#define FOR_TSAN 1
#endif
#endif
#if defined(__SANITIZE_ADDRESS__)
#define FOR_ASAN 1
#endif
#if defined(__SANITIZE_THREAD__)
#define FOR_TSAN 1
#endif
#if defined(FOR_ASAN)
#include <sanitizer/asan_interface.h>
#include <sanitizer/common_interface_defs.h>
#endif
#if defined(FOR_TSAN)
#include <sanitizer/tsan_interface.h>
#endif

/* Below each stack. More than one probe of a frame reaches (PROBE_REACH in zex_rt.c),
 * and whole pages on every system. */
#define GUARD ((size_t)128 << 10)
/* The loop of a worker, and the C functions that run there. */
#define WORKER_STACK ((size_t)8 << 20)
/* This many stacks are requested from the system at once. */
#define BATCH 64

#if defined(_WIN32)
/* A stack begins with this much memory and grows page by page: Windows does that when the guard
 * page below is touched. Most tasks need no more, and each page more costs about 2.5 us, once. */
#define STACK_START ((size_t)16 << 10)
/* Once the stack is used up, Windows gives this much more to whoever reports it (`on_fault` in
 * zex_rt.c). It lies in the guard, together with two pages that Windows wants for itself; what
 * is left below is still more than one probe reaches. */
#define STACK_SPARED ((size_t)32 << 10)
#define STACK_BELOW (STACK_SPARED + 8192)

/* Only `pack` asks for these, and on Windows no stack is put away so far. */
enum { PROT_NONE = 0, PROT_READ = 1, PROT_WRITE = 2, MADV_DONTNEED = 4 };
static int mprotect(void *at, size_t n, int how) {
    (void)at;
    (void)n;
    (void)how;
    zx_set_errno(EINVAL);
    return -1;
}
static int madvise(void *at, size_t n, int how) { return mprotect(at, n, how); }

/* A worker comes from `_aligned_malloc`, and that isn't for `free`. */
#define free(p) _Generic((p), struct worker *: _aligned_free, default: free)(p)
/* The pause between two looks of `seek`, the only one that sleeps here. The shortest sleep of
 * Windows takes half a millisecond and nobody can end it, so this only lets others run. The
 * worker looks again soon in any case (`left` in `look_around`), and a poke ends that wait. */
static int let_run(void) {
    SwitchToThread();
    return 0;
}
#undef nanosleep
#define nanosleep(t, left) ((void)(t), (void)(left), let_run())
#endif

/* A stack and where it was left. */
typedef struct side {
    void *sp;
    /* The lowest address of the stack, above the guard; NULL for a thread's stack and
     * for a task that hasn't run yet. */
    char *low;
#if defined(FOR_ASAN)
    const void *bottom;
    size_t size;
    void *fake;
#endif
#if defined(FOR_TSAN)
    void *fiber;
#endif
} side;

typedef struct zx_task {
    zx_job j;
    /* Its context: that of `j`, or the thread's for the main task. */
    zx_run *run;
    side at;
    /* The worker it started on, where it stays; NULL: none yet. */
    struct worker *home;
    /* The next one that can run. */
    struct zx_task *next;
    /* The next one in the inbox. Separate from `next`, since a task that came back from
     * away is already in `ready` when it is made ready. */
    struct zx_task *next_in;
    /* The worker's tasks that have started and aren't done. */
    struct zx_task *live_next, *live_prev;
    /* Touched only by whoever has the worker. `away`: AWAY while it runs on a thread
     * that lost the worker, BACK from when it came back until it runs. A task is never
     * in a queue twice, so during that time it isn't made ready; `woke` records that it
     * was, for the wait it is about to begin. */
    uint8_t away;
    bool woke;
    /* Its wait for a file: during it the timers of `home` hold `file.rest`. */
    zx_file_wait file;
    /* Touched only by whoever has the worker. `rests`: it has been off its stack since this
     * `tick` of the worker, in a wait during which the stack may be put away; 0: it isn't.
     * `packed`: the used part of its stack, which isn't in place meanwhile (`pack`, `put_by`);
     * NULL: it is. `barred`: touching the stack ends the program (shuffling only). */
    uint32_t rests;
    bool barred;
    uint64_t *packed;
} zx_task;

typedef struct queue {
    zx_task *first, *last;
} queue;

/* A stack that nobody uses. */
typedef struct spare {
    char *low;
    /* Its memory is still there. */
    bool warm;
} spare;

/* Tasks and what they wait for: a task stays with its worker all its life. One
 * thread at a time has the worker (`state`). Everything up to `lock` is touched only
 * by that thread, and only on its loop or in `in`/`out` of a task. */
typedef struct worker {
    queue ready;
    /* Those that have started and aren't done; `cold`: the ones whose stack is put away. */
    zx_task *live, *cold;
    /* Putting stacks away (`pack_some`): the next task of `live` to look at, NULL
     * between two rounds; the number of the round, never 0; when the next one is due;
     * the beat (`ST_BEAT`) when this one started; whether it left one for later; and the
     * beat of the last round that left none. */
    zx_task *look;
    uint32_t tick;
    bool later;
    int64_t round_at;
    uint64_t round_beat, clean;
    /* The bytes of copies given back to `malloc` since the last round. */
    size_t given;
    spare *spares;
    size_t spares_n, spares_room, spares_warm;
    /* The stacks of the last batch that were never used. */
    char *fresh;
    size_t fresh_left;
    /* A heap, with the earliest to expire on top. */
    zx_rest **timers;
    int32_t timers_n, timers_room;
    uint32_t turns;
    uint64_t dice;
    /* It told its tasks that the program is ending. */
    bool swept;
    /* Whoever has it put `main` aside: only the first thread runs that. */
    bool main_held;
    /* The running task, while `state` says IN_TASK. */
    zx_task *cur;
    /* It sleeps here. Others poke it, after they changed `asleep`. */
    zx_poller poll;

    /* Who has it, and how (`ST`): changed by whoever has it, and from IN_TASK by
     * a thread that takes it over. */
    _Alignas(64) uint64_t state;
    /* The state the watcher offers to a spare thread; 0: none. */
    uint64_t offered;
    /* Tasks that started here and aren't done (atomic: the watcher reads it). */
    int32_t live_n;
    /* The first thread is waiting for this worker (only for the first worker). */
    bool recall;
    /* What the watcher saw last, and when: only the watcher touches these. */
    uint64_t seen;
    int64_t seen_at;

    /* `lock` guards what follows. */
    _Alignas(64) int32_t lock;
    /* Tasks of this worker that others made ready. */
    queue inbox;
    /* Tasks that were away and are coming back. */
    queue back;
    /* Tasks that haven't started: any worker with nothing to do takes them. */
    queue unborn;
    int32_t unborn_n;
    /* It is asleep, or about to be. Whoever has something for it changes this and calls
     * `poke`. `uncounted`: during that time it isn't in `zx_active`. */
    bool asleep, uncounted;
    /* It is one of the `seekers` when it wakes up. */
    bool seeks;

    _Alignas(64) int64_t begun;
    int64_t died;
} worker;

/* A thread that runs tasks, with the worker it has. If a task computes for long
 * without the runtime, a spare thread takes the worker and runs the others; the task
 * continues where it is, and comes back as a ready task of the worker when it wants
 * the runtime (`in`). The first thread is `main` when `main` starts the first task,
 * on the thread's stack, and its loop has a stack of its own; any other thread's
 * loop runs on the thread's stack. */
typedef struct exec {
    side loop;
    /* NULL: it is spare. */
    worker *w;
    /* What the task that ran asks of the loop once it is off its stack. */
    zx_task *ended, *homing;
    /* Where the thread's stack ends. */
    uintptr_t thread_top, thread_low;
    /* How many operations the running task has done without a wait. */
    uint32_t streak;
    uint64_t dice;
    int32_t id;
    /* While it is spare and asleep: it sleeps on `cv` until `told`; `next_spare` is the
     * one that went to sleep before it. `joins`: created as a spare thread, joined at the end; `joined`:
     * the end joins this one (set and read under `spare_mu`), otherwise it detaches itself. */
    pthread_cond_t cv;
    struct exec *next_spare;
    bool told, joins, joined;
    pthread_t thread;
} exec;

/* `state` of a worker: a number that grows each time a task starts running, who has it,
 * and how. ACTIVE: in the loop or in the runtime; IN_TASK: in the code of `cur`, and
 * another thread may take it; FREE: nobody has it, and a spare thread may take it. */
enum { ACTIVE = 0, IN_TASK = 1, FREE = 2 };
/* `away` of a task. */
enum { AWAY = 1, BACK = 2 };
#define ST(beat, e, how) ((uint64_t)(beat) << 16 | (uint64_t)(e) << 2 | (uint64_t)(how))
#define ST_BEAT(s) ((s) >> 16)
#define ST_WHO(s) ((int32_t)((s) >> 2 & 0x3FFF))
#define ST_HOW(s) ((int32_t)((s)&3))

#define MOST_WORKERS 1024
static worker *workers[MOST_WORKERS];
/* How many there are, and how many there may be. */
static int32_t workers_n, workers_max;
static int32_t workers_lock;
/* How many sleep, and how many look for tasks of others. */
static int32_t sleepers, seekers;
/* All threads that run tasks; the spare ones are created when needed. */
static exec *execs[2 * MOST_WORKERS];
static int32_t execs_n, spares_made;
/* The first thread, while `main` is a task. */
static exec *first_exec;
/* Sleeping spare threads, the last one first, and the first thread while it waits for
 * the first worker; `spares_quit`: the program is ending. All under `spare_mu`. */
static pthread_mutex_t spare_mu = PTHREAD_MUTEX_INITIALIZER;
static exec *spares_top;
static bool first_asleep, spares_quit;
/* Spare threads the system refused to create. */
static int32_t spares_failed;
/* The watcher: a separate thread that runs no task and looks for a worker that is
 * stuck. `watch_asleep`: it sleeps until a worker wakes up, since all were asleep
 * when it looked; `watch_told`: one did. Under `watch_mu`, except that
 * `watch_asleep` is read without it. */
static pthread_mutex_t watch_mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t watch_cv;
static bool watch_asleep, watch_slow, watch_told, watch_quit, watch_made;
/* For `zx_task_dump`: sleepers and workers when it last went to sleep for good. */
static int32_t watch_slept_on[2];
static pthread_t watch_thread;
/* How long a worker is stuck before another thread takes it, and how
 * often the watcher looks, in ns. */
static int64_t slice = 1000000, watch_every = 1000000;
/* Set once in each thread that has one. */
static _Thread_local exec *ex_tl;
#if defined(_WIN32)
/* gcc's thread variables are looked up by a function there that takes 20 ns, and this one is
 * asked for several times in each switch. So the system's own kind keeps a copy. Without a
 * slot `TlsGetValue` gives NULL, and the variable itself is read each time. */
static DWORD ex_slot = TLS_OUT_OF_INDEXES;
__attribute__((constructor)) static void reserve_slot(void) { ex_slot = TlsAlloc(); }
/* Not part of the caller, who may be on another thread after a switch. */
__attribute__((noinline)) static exec *ex_first(void) {
    __asm__ volatile("" ::: "memory");
    exec *e = ex_tl;
    if (e != NULL) {
        TlsSetValue(ex_slot, e);
    }
    return e;
}
static exec *ex_now(void) {
    exec *e = TlsGetValue(ex_slot);
    return e != NULL ? e : ex_first();
}
#else
/* What a task asks of the thread: read each time, as a task may move to another one. */
__attribute__((noinline)) static exec *ex_now(void) {
    __asm__ volatile("" ::: "memory");
    return ex_tl;
}
#endif
static zx_task main_task;
/* `main` waits here for all tasks once it is done (`zx_ends`). */
static zx_waitq all_ended;
/* Started by threads that aren't workers. */
static int64_t begun_outside;
/* ZEX_RT_CHAOS: for testing everything that depends on who runs when. */
static uint64_t chaos;
/* Shuffling only: how often each path of lending was taken, added to the file
 * `ZEX_RT_COUNTS` names when the program ends. A spare thread took a worker; a task found
 * its worker taken and went home; a wake came while the task was away; `park` returned
 * because of that; the wake came while it was in `back`; the first worker was recalled
 * for `main`; the system refused a spare thread. Then: a stack was put away; it came
 * back; it stayed because a group was open; there was no memory for its copy; it was
 * filled with BLANK and not barred; a round put it away (`pack_some`; the others went
 * when their task parked); enough copies were freed to give the memory back (`trim`). */
enum {
    C_TAKEN,
    C_HOMED,
    C_WOKE,
    C_PARK_WOKE,
    C_IN_BACK,
    C_RECALL,
    C_NO_THREAD,
    C_PACKED,
    C_UNPACKED,
    C_PINNED,
    C_NO_MEMORY,
    C_PAINTED,
    C_BY_ROUND,
    C_TRIMS,
    C_N
};
static int64_t counts[C_N];
#define COUNT(k)                                                                       \
    do {                                                                               \
        if (ZX_UNLIKELY(chaos != 0)) {                                                 \
            __atomic_add_fetch(&counts[k], 1, __ATOMIC_RELAXED);                       \
        }                                                                              \
    } while (0)

/* Others check without the lock whether a worker's inbox is empty (`first`). What they see
 * may be stale, and where it matters they look again with the lock. It is still written as
 * an atomic, since C gives no meaning to a plain write that is read concurrently. */
static inline void set_first(queue *q, zx_task *t) {
    __atomic_store_n(&q->first, t, __ATOMIC_RELAXED);
}

static void put(queue *q, zx_task *t) {
    t->next = NULL;
    if (q->last != NULL) {
        q->last->next = t;
    } else {
        set_first(q, t);
    }
    q->last = t;
}

static zx_task *take(queue *q) {
    zx_task *t = q->first;
    if (t != NULL) {
        set_first(q, t->next);
        if (q->first == NULL) {
            q->last = NULL;
        }
    }
    return t;
}

/* The same for the inbox. */
static void put_in(queue *q, zx_task *t) {
    t->next_in = NULL;
    if (q->last != NULL) {
        q->last->next_in = t;
    } else {
        set_first(q, t);
    }
    q->last = t;
}

static zx_task *take_in(queue *q) {
    zx_task *t = q->first;
    if (t != NULL) {
        set_first(q, t->next_in);
        if (q->first == NULL) {
            q->last = NULL;
        }
    }
    return t;
}

static uint64_t roll_of(uint64_t *dice) {
    /* xorshift64*: only decides who goes first. */
    *dice ^= *dice >> 12;
    *dice ^= *dice << 25;
    *dice ^= *dice >> 27;
    return *dice * 0x2545F4914F6CDD1DULL >> 33;
}

static uint64_t roll(worker *w) { return roll_of(&w->dice); }

static void mix(worker *w, queue *q) {
    for (uint64_t n = roll(w) % 4; n > 0 && q->first != q->last; n -= 1) {
        put(q, take(q));
    }
}

/* ------------------------------------------------------- sleep and wake */

/* `w` is locked, and asleep. */
static void rouse(worker *w) {
    __atomic_store_n(&w->asleep, false, __ATOMIC_RELAXED); /* see `call_help` */
    __atomic_sub_fetch(&sleepers, 1, __ATOMIC_SEQ_CST);
    if (w->uncounted) {
        w->uncounted = false;
        zx_one_more();
    }
}

static void put_first(queue *q, zx_task *t) {
    t->next = q->first;
    if (q->last == NULL) {
        q->last = t;
    }
    set_first(q, t);
}

static void poke(worker *w) { zx_poll_poke(&w->poll); }

/* Others made tasks of `w` ready, or tasks came back. Checked without the lock. */
static bool mail(worker *w) {
    return __atomic_load_n(&w->inbox.first, __ATOMIC_RELAXED) != NULL ||
           __atomic_load_n(&w->back.first, __ATOMIC_RELAXED) != NULL;
}

/* `t` of `w` can run; the caller has `w`. */
static void ready(worker *w, zx_task *t, bool first) {
    if (ZX_UNLIKELY(t->away != 0)) {
        /* It is running elsewhere, about to wait, or already in `ready` to continue with that.
         * When it continues, it doesn't wait (`park`). */
        COUNT(C_WOKE);
        if (t->away == BACK) {
            COUNT(C_IN_BACK);
        }
        t->woke = true;
        return;
    }
    (first ? put_first : put)(&w->ready, t);
}

static void wake(zx_task *t) {
    worker *w = t->home;
    exec *e = ex_now();
    if (e != NULL && e->w == w) {
        /* Either this thread has the worker, or a task of it runs here: in that case only if
         * nobody has taken it meanwhile. */
        uint64_t s = __atomic_load_n(&w->state, __ATOMIC_ACQUIRE);
        if (s == ST(ST_BEAT(s), e->id, ACTIVE)) {
            ready(w, t, t->run->first);
            return;
        }
        if (s == ST(ST_BEAT(s), e->id, IN_TASK) &&
            __atomic_compare_exchange_n(&w->state, &s, ST(ST_BEAT(s), e->id, ACTIVE), false,
                                        __ATOMIC_ACQUIRE, __ATOMIC_RELAXED)) {
            ready(w, t, t->run->first);
            __atomic_store_n(&w->state, s, __ATOMIC_RELEASE);
            return;
        }
    }
    zx_lock(&w->lock);
    put_in(&w->inbox, t);
    bool sleeps = w->asleep;
    if (sleeps) {
        rouse(w);
    }
    zx_unlock(&w->lock);
    if (sleeps) {
        poke(w);
    }
}

static void start_worker(void);

/* Some task somewhere hasn't started. The fence: whoever saw a seeker there and left its task
 * to it is seen by us once we are no longer a seeker (`call_help` has the matching one). */
static bool unborn_somewhere(void) {
    __atomic_thread_fence(__ATOMIC_SEQ_CST);
    int32_t n = __atomic_load_n(&workers_n, __ATOMIC_ACQUIRE);
    for (int32_t i = 0; i < n; i += 1) {
        if (__atomic_load_n(&workers[i]->unborn_n, __ATOMIC_RELAXED) != 0) {
            return true;
        }
    }
    return false;
}

/* There is a task that hasn't started, and its worker is busy. One seeker at a time
 * looks for such tasks; when it finds something it calls the next. */
static void call_help(void) {
    do {
        /* Either we see a worker that went to sleep, or it sees the task. */
        __atomic_thread_fence(__ATOMIC_SEQ_CST);
        if (__atomic_load_n(&seekers, __ATOMIC_RELAXED) != 0) {
            return;
        }
        int32_t n = __atomic_load_n(&workers_n, __ATOMIC_ACQUIRE);
        if (__atomic_load_n(&sleepers, __ATOMIC_RELAXED) == 0) {
            if (n < __atomic_load_n(&workers_max, __ATOMIC_RELAXED)) {
                start_worker();
            }
            return;
        }
        int32_t none = 0;
        if (!__atomic_compare_exchange_n(&seekers, &none, 1, false, __ATOMIC_SEQ_CST,
                                         __ATOMIC_RELAXED)) {
            return;
        }
        for (int32_t i = 0; i < n; i += 1) {
            worker *w = workers[i];
            if (!__atomic_load_n(&w->asleep, __ATOMIC_RELAXED)) {
                continue;
            }
            zx_lock(&w->lock);
            bool sleeps = w->asleep;
            if (sleeps) {
                /* It is the seeker: it is already counted. */
                w->seeks = true;
                rouse(w);
            }
            zx_unlock(&w->lock);
            if (sleeps) {
                poke(w);
                return;
            }
        }
        if (ZX_UNLIKELY(chaos != 0)) {
            sched_yield();
        }
        __atomic_sub_fetch(&seekers, 1, __ATOMIC_SEQ_CST);
        /* All that slept have woken up meanwhile. One that we passed may be asleep again, or
         * all are busy now and there may be room for another; and whoever saw us as the seeker
         * called nobody. This ends: the next time round we return, or are the seeker again. */
    } while (unborn_somewhere() && (__atomic_load_n(&sleepers, __ATOMIC_SEQ_CST) != 0 ||
                                    __atomic_load_n(&workers_n, __ATOMIC_ACQUIRE) <
                                        __atomic_load_n(&workers_max, __ATOMIC_RELAXED)));
}

/* A seeker that has something else to do now: others may have relied on it. */
static void seeks_no_more(void) {
    __atomic_sub_fetch(&seekers, 1, __ATOMIC_SEQ_CST);
    if (unborn_somewhere()) {
        call_help();
    }
}

/* ------------------------------------------------------------ lending */

static void start_spare(void);
static void change(side *from, side *to, bool ends);
/* There may be a second thread; otherwise nothing is lent. */
static bool lending;

/* Wakes the spare thread that went to sleep last; false: none is asleep. Under `spare_mu`. */
static bool wake_spare(void) {
    exec *e = spares_top;
    if (e == NULL) {
        return false;
    }
    spares_top = e->next_spare;
    e->told = true;
    pthread_cond_signal(&e->cv);
    return true;
}

/* A spare thread is to take `v` while its state is still `s`. For the first worker it
 * is the first thread, if that has none: it can continue `main` as well. */
static void offer(worker *v, uint64_t s) {
    __atomic_store_n(&v->offered, s, __ATOMIC_RELEASE);
    pthread_mutex_lock(&spare_mu);
    bool woke = v == workers[0] && first_asleep;
    if (woke) {
        first_exec->told = true;
        pthread_cond_signal(&first_exec->cv);
    } else {
        woke = wake_spare();
    }
    pthread_mutex_unlock(&spare_mu);
    if (!woke) {
        start_spare();
    }
}

/* One look by the watcher. True: a worker that is awake has other work (a task that
 * has started, or mail), whether or not it is running a task right now, so the
 * watcher looks again soon. Only the watcher touches `seen` and `seen_at`. */
static bool scan(void) {
    int64_t now = zx_steady_ns();
    bool waits = false;
    int32_t n = __atomic_load_n(&workers_n, __ATOMIC_ACQUIRE);
    for (int32_t i = 0; i < n; i += 1) {
        worker *v = workers[i];
        uint64_t s = __atomic_load_n(&v->state, __ATOMIC_ACQUIRE);
        /* Only if a task that has started, or mail, is waiting there. One that hasn't started
         * is taken by any worker with nothing to do (`steal`), and an extra thread for it
         * would only make more threads compute than there are cores. */
        const zx_task *cur = __atomic_load_n(&v->cur, __ATOMIC_RELAXED);
        int32_t others = __atomic_load_n(&v->live_n, __ATOMIC_RELAXED) - (cur != &main_task);
        /* `main` isn't in `live_n`. If a thread other than the first is computing here, `main`
         * may be waiting, and the first thread could continue it. */
        if (i == 0 && first_exec != NULL && ST_WHO(s) != first_exec->id) {
            others += 1;
        }
        /* Tasks of other workers may wait for files that only this one hears about. */
        if (others <= 0 && !mail(v) && __atomic_load_n(&v->poll.guests, __ATOMIC_RELAXED) == 0) {
            continue;
        }
        if (!__atomic_load_n(&v->asleep, __ATOMIC_RELAXED)) {
            waits = true;
        }
        if (ST_HOW(s) != IN_TASK) {
            continue;
        }
        if (s != v->seen) {
            v->seen = s;
            v->seen_at = now;
            continue;
        }
        /* Offered again at each look: the spare thread that was woken may have
         * taken a free worker instead. */
        if (now - v->seen_at >= slice) {
            offer(v, s);
        }
    }
    return waits;
}

/* The watcher thread. It looks every `watch_every`, up to 16 times less often while
 * no worker that is awake has other work, and sleeps while all workers sleep. A
 * worker that wakes up tells it if it is sleeping or looking less often
 * (`watch_slow`), and it looks again at once. For sleeping, each side writes its own
 * flag, then a fence, then reads the other's, so one of them sees the other; for
 * `watch_slow` a miss only costs one look. */
static void *watch_main(void *arg) {
    (void)arg;
    int64_t every = watch_every;
    pthread_mutex_lock(&watch_mu);
    while (!watch_quit) {
        /* Set once per round, and left on while it looks: a worker that wakes up at any
         * time during the round tells it. */
        __atomic_store_n(&watch_slow, every > watch_every, __ATOMIC_RELAXED);
        if (!watch_told) {
            zx_cond_wait(&watch_cv, &watch_mu, zx_steady_ns() + every);
        }
        if (watch_quit) {
            break;
        }
        if (watch_told) {
            watch_told = false;
            every = watch_every;
        }
        pthread_mutex_unlock(&watch_mu);
        bool waits = scan();
        every = waits ? watch_every : every * 2 < 16 * watch_every ? every * 2 : 16 * watch_every;
        __atomic_store_n(&watch_asleep, true, __ATOMIC_SEQ_CST);
        __atomic_thread_fence(__ATOMIC_SEQ_CST);
        /* No worker yet (this thread starts before the first): that isn't "all asleep". */
        int32_t slept = __atomic_load_n(&sleepers, __ATOMIC_SEQ_CST);
        int32_t n = __atomic_load_n(&workers_n, __ATOMIC_SEQ_CST);
        bool all = n > 0 && slept >= n;
        pthread_mutex_lock(&watch_mu);
        if (all && !waits) {
            watch_slept_on[0] = slept;
            watch_slept_on[1] = n;
            while (!watch_told && !watch_quit) {
                pthread_cond_wait(&watch_cv, &watch_mu);
            }
            every = watch_every;
        }
        /* Told while it was looking: a worker woke up meanwhile. */
        if (watch_told) {
            watch_told = false;
            every = watch_every;
        }
        __atomic_store_n(&watch_asleep, false, __ATOMIC_SEQ_CST);
    }
    pthread_mutex_unlock(&watch_mu);
    return NULL;
}

/* A worker woke up, or started: if the watcher is sleeping or looking less
 * often, it looks again at once. */
static void wake_watcher(void) {
    __atomic_thread_fence(__ATOMIC_SEQ_CST);
    if (__atomic_load_n(&watch_asleep, __ATOMIC_SEQ_CST) ||
        __atomic_load_n(&watch_slow, __ATOMIC_RELAXED)) {
        pthread_mutex_lock(&watch_mu);
        watch_told = true;
        pthread_cond_signal(&watch_cv);
        pthread_mutex_unlock(&watch_mu);
    }
}

/* Starts the watcher; without it nothing is lent. */
static void start_watcher(void) {
    zx_cond_make(&watch_cv);
    pthread_attr_t a;
    pthread_attr_init(&a);
    pthread_attr_setstacksize(&a, 256 * 1024);
    watch_made = pthread_create(&watch_thread, &a, watch_main, NULL) == 0;
    pthread_attr_destroy(&a);
    if (!watch_made) {
        lending = false;
        COUNT(C_NO_THREAD);
    }
}

/* The program is ending, and so is the watcher. */
static void end_watcher(void) {
    if (!watch_made) {
        return;
    }
    pthread_mutex_lock(&watch_mu);
    watch_quit = true;
    pthread_cond_signal(&watch_cv);
    pthread_mutex_unlock(&watch_mu);
    pthread_join(watch_thread, NULL);
    watch_made = false;
}

/* `e` takes `v`, whose task `cur` continues where it is: away. */
static void take_over(exec *e, worker *v, uint64_t s) {
    __atomic_store_n(&v->offered, 0, __ATOMIC_RELAXED);
    zx_task *cur = __atomic_load_n(&v->cur, __ATOMIC_RELAXED);
    cur->away = AWAY;
    COUNT(C_TAKEN);
    (void)s;
    e->w = v;
}

/* `e` takes `v` if it is offered and its task is still running. Under `spare_mu`. */
static bool take_offered(exec *e, worker *v) {
    uint64_t o = __atomic_load_n(&v->offered, __ATOMIC_ACQUIRE);
    if (o == 0) {
        return false;
    }
    /* The task keeps running, and so does the worker. Counted beforehand, as the task may
     * come home (`go_home`) as soon as the worker is taken. */
    zx_one_more();
    uint64_t s = o;
    if (__atomic_compare_exchange_n(&v->state, &s, ST(ST_BEAT(o), e->id, ACTIVE), false,
                                    __ATOMIC_ACQUIRE, __ATOMIC_RELAXED)) {
        take_over(e, v, o);
        return true;
    }
    /* The task moved on: its thread is counted, unless all sleep for good. */
    zx_one_less();
    /* This offer is withdrawn, but not a newer one (`s` is what the worker is doing now):
     * whoever gives up its worker offers it only once. */
    __atomic_compare_exchange_n(&v->offered, &o, 0, false, __ATOMIC_RELAXED, __ATOMIC_RELAXED);
    return false;
}

/* `e` has no worker, and takes one that is waiting for a thread. Under `spare_mu`. */
static bool find_worker(exec *e) {
    int32_t n = __atomic_load_n(&workers_n, __ATOMIC_ACQUIRE);
    if (e == first_exec) {
        /* Only it runs `main`, so it waits for the first worker only. */
        worker *v = workers[0];
        uint64_t s = __atomic_load_n(&v->state, __ATOMIC_ACQUIRE);
        if (ST_HOW(s) == FREE &&
            __atomic_compare_exchange_n(&v->state, &s, ST(ST_BEAT(s), e->id, ACTIVE), false,
                                        __ATOMIC_ACQUIRE, __ATOMIC_RELAXED)) {
            __atomic_store_n(&v->recall, false, __ATOMIC_RELAXED);
            e->w = v;
            return true;
        }
        /* Its task is computing, and so may be all spare threads: then nobody else comes. */
        if (take_offered(e, v)) {
            __atomic_store_n(&v->recall, false, __ATOMIC_RELAXED);
            if (v->main_held) {
                /* Put aside for this thread, which now has the worker itself. */
                v->main_held = false;
                put_first(&v->ready, &main_task);
            }
            return true;
        }
        if (!__atomic_load_n(&v->recall, __ATOMIC_RELAXED)) {
            __atomic_store_n(&v->recall, true, __ATOMIC_RELEASE);
            poke(v);
        }
        return false;
    }
    for (int32_t i = 0; i < n; i += 1) {
        worker *v = workers[i];
        uint64_t s = __atomic_load_n(&v->state, __ATOMIC_ACQUIRE);
        if (ST_HOW(s) == FREE && !(i == 0 && first_exec != NULL) &&
            __atomic_compare_exchange_n(&v->state, &s, ST(ST_BEAT(s), e->id, ACTIVE), false,
                                        __ATOMIC_ACQUIRE, __ATOMIC_RELAXED)) {
            e->w = v;
            return true;
        }
        if (take_offered(e, v)) {
            return true;
        }
    }
    return false;
}

/* `e` has no worker: it waits until it takes one. False: the program is
 * ending, and the thread with it. */
static bool spare_wait(exec *e) {
    pthread_mutex_lock(&spare_mu);
    while (!find_worker(e)) {
        if (e == first_exec) {
            first_asleep = true;
        } else if (!spares_quit) {
            e->next_spare = spares_top;
            spares_top = e;
        }
        /* One that gets here after the end sleeps for good: it isn't joined. */
        while (!e->told) {
            pthread_cond_wait(&e->cv, &spare_mu);
        }
        e->told = false;
        if (e == first_exec) {
            first_asleep = false;
        } else if (spares_quit) {
            /* Taken off the stack just before the end: nobody joins it. */
            bool alone = e->joins && !e->joined;
            pthread_mutex_unlock(&spare_mu);
            if (alone) {
                pthread_detach(pthread_self());
            }
            return false;
        }
    }
    pthread_mutex_unlock(&spare_mu);
    return true;
}

/* `e` lets go of `w`, which it has: a spare thread takes it, or for `main` the first. */
static void let_go(exec *e, worker *w) {
    e->w = NULL;
    uint64_t s = __atomic_load_n(&w->state, __ATOMIC_RELAXED);
    __atomic_store_n(&w->state, ST(ST_BEAT(s), 0, FREE), __ATOMIC_RELEASE);
    pthread_mutex_lock(&spare_mu);
    if (w == workers[0] && first_exec != NULL) {
        if (first_asleep) {
            first_exec->told = true;
            pthread_cond_signal(&first_exec->cv);
        }
    } else {
        /* None: `e` takes it again, since it is looking for a worker now. */
        wake_spare();
    }
    pthread_mutex_unlock(&spare_mu);
}

/* The program is ending: the sleeping spare threads end too. */
static void end_spares(void) {
    exec *ended[2 * MOST_WORKERS];
    int32_t n = 0;
    pthread_mutex_lock(&spare_mu);
    spares_quit = true;
    for (exec *e = spares_top; e != NULL; e = e->next_spare) {
        e->told = true;
        pthread_cond_signal(&e->cv);
        if (e->joins) {
            e->joined = true;
            ended[n++] = e;
        }
    }
    spares_top = NULL;
    pthread_mutex_unlock(&spare_mu);
    for (int32_t i = 0; i < n; i += 1) {
        pthread_join(ended[i]->thread, NULL);
    }
}

/* The task that ran here found its worker taken, and is off its stack now: it goes
 * back to the worker, and this thread is spare. */
static void go_home(exec *e) {
    zx_task *t = e->homing;
    worker *w = t->home;
    e->homing = NULL;
    e->w = NULL;
    zx_lock(&w->lock);
    put(&w->back, t);
    bool sleeps = w->asleep;
    if (sleeps) {
        rouse(w);
    }
    zx_unlock(&w->lock);
    if (sleeps) {
        poke(w);
    }
    /* See `take_over`. */
    zx_one_less();
}

/* A task wants its worker for the runtime. If another thread has taken it meanwhile,
 * the task goes back there first, and continues on the thread that has it now. */
static void in(zx_task *t) {
    exec *e = ex_now();
    worker *w = t->home;
    uint64_t s = ST(ST_BEAT(__atomic_load_n(&w->state, __ATOMIC_RELAXED)), e->id, IN_TASK);
    if (ZX_LIKELY(__atomic_compare_exchange_n(&w->state, &s, ST(ST_BEAT(s), e->id, ACTIVE),
                                              false, __ATOMIC_ACQUIRE, __ATOMIC_RELAXED))) {
        return;
    }
    COUNT(C_HOMED);
    e->homing = t;
    change(&t->at, &e->loop, false);
}

/* The task continues with its own code: from now on another thread may take the worker. */
static void out(zx_task *t) {
    exec *e = ex_now();
    worker *w = t->home;
    __atomic_store_n(&w->cur, t, __ATOMIC_RELAXED);
    uint64_t s = __atomic_load_n(&w->state, __ATOMIC_RELAXED);
    __atomic_store_n(&w->state, ST(ST_BEAT(s) + 1, e->id, IN_TASK), __ATOMIC_RELEASE);
}

/* See `zx_sched`. Does at once what the watcher does after a while, and is the only way
 * with one worker, which has no watcher. The task goes home when it wants the runtime
 * again, as after any lending; if nobody came for the worker, it still has it. */
void zx_task_give_up(void);
void zx_task_give_up(void) {
    const exec *e = ex_now();
    worker *w = e != NULL ? e->w : NULL;
    if (w == NULL) {
        return;
    }
    uint64_t s = __atomic_load_n(&w->state, __ATOMIC_ACQUIRE);
    if (s == ST(ST_BEAT(s), e->id, IN_TASK)) {
        offer(w, s);
    }
}

static inline void breathe(void) {
#if defined(__aarch64__)
    __asm__ volatile("yield");
#elif defined(__x86_64__)
    __asm__ volatile("pause");
#endif
}

/* Takes about half of another worker's tasks that haven't started. A single one is
 * most likely about to run where it is, so it has to be there at two looks in a row:
 * `seen` is the one from the last look. `*any`: there was one. */
static bool steal(worker *w, int64_t *seen, bool *any) {
    int32_t n = __atomic_load_n(&workers_n, __ATOMIC_ACQUIRE);
    uint64_t from = roll(w);
    int64_t single = 0;
    for (int32_t i = 0; i < n; i += 1) {
        worker *v = workers[(from + (uint64_t)i) % (uint64_t)n];
        if (v == w || __atomic_load_n(&v->unborn_n, __ATOMIC_RELAXED) == 0) {
            continue;
        }
        queue got = {NULL, NULL};
        int32_t k = 0;
        zx_lock(&v->lock);
        if (v->unborn_n > 0) {
            *any = true;
            if (v->unborn_n > 1 || v->unborn.first->j.r.id == *seen) {
                for (k = 0; k < (v->unborn_n + 1) / 2 && k < 64; k += 1) {
                    put(&got, take(&v->unborn));
                }
                __atomic_store_n(&v->unborn_n, v->unborn_n - k, __ATOMIC_RELAXED);
            } else if (single == 0) {
                single = v->unborn.first->j.r.id;
            }
        }
        zx_unlock(&v->lock);
        if (k > 0) {
            zx_lock(&w->lock);
            for (zx_task *t; (t = take(&got)) != NULL;) {
                put(&w->unborn, t);
            }
            __atomic_store_n(&w->unborn_n, w->unborn_n + k, __ATOMIC_RELAXED);
            zx_unlock(&w->lock);
            return true;
        }
    }
    *seen = single;
    return false;
}

/* `w` is one of the seekers. True: it has tasks now, and no longer is one. */
static bool seek(worker *w) {
    int64_t seen = 0;
    int empty = 0;
    int64_t pause = 4000;
    for (int round = 0; round < 24 && empty < 3; round += 1) {
        bool any = false;
        if (steal(w, &seen, &any)) {
            __atomic_sub_fetch(&seekers, 1, __ATOMIC_SEQ_CST);
            call_help();
            return true;
        }
        empty = any ? 0 : empty + 1;
        if (mail(w)) {
            break;
        }
        if (round < 8) {
            for (int i = 0; i < 200; i += 1) {
                breathe();
            }
        } else {
            /* Somebody starts one after the other and runs them all. */
            struct timespec t = {.tv_sec = 0, .tv_nsec = pause};
            nanosleep(&t, NULL);
            pause = pause < 128000 ? pause * 2 : pause;
        }
    }
    __atomic_sub_fetch(&seekers, 1, __ATOMIC_SEQ_CST);
    return false;
}

static void cool(worker *w);
static bool packs_later(const worker *w);
static int64_t trim(worker *w);

/* Nothing can run here. Returns when something may. */
static void look_around(worker *w) {
    static const int64_t MOMENT = 200000;
    if (!w->seeks) {
        __atomic_add_fetch(&seekers, 1, __ATOMIC_SEQ_CST);
    }
    w->seeks = false;
    if (seek(w)) {
        return;
    }
    int64_t trim_at = trim(w);
    zx_lock(&w->lock);
    /* `after_main` only wakes those asleep; the others see the end here, or in `loop`. */
    if (w->inbox.first != NULL || w->back.first != NULL || w->unborn.first != NULL ||
        (w->main_held && __atomic_load_n(&w->recall, __ATOMIC_ACQUIRE)) ||
        (!w->swept && __atomic_load_n(&zx_ends, __ATOMIC_ACQUIRE))) {
        zx_unlock(&w->lock);
        /* The search is over, maybe too early to see everything; what came here may take long. */
        if (unborn_somewhere()) {
            call_help();
        }
        return;
    }
    __atomic_store_n(&w->asleep, true, __ATOMIC_RELAXED);
    __atomic_add_fetch(&sleepers, 1, __ATOMIC_SEQ_CST);
    zx_unlock(&w->lock);
    /* Whoever puts a task somewhere looks for sleepers afterwards, and we look for
     * tasks: one of us sees the other. */
    __atomic_thread_fence(__ATOMIC_SEQ_CST);
    bool left = false;
    int32_t n = __atomic_load_n(&workers_n, __ATOMIC_ACQUIRE);
    for (int32_t i = 0; i < n; i += 1) {
        left = left || __atomic_load_n(&workers[i]->unborn_n, __ATOMIC_RELAXED) != 0;
    }
    if (!left) {
        cool(w);
    }
    if (__atomic_load_n(&sleepers, __ATOMIC_SEQ_CST) >= n) {
        /* Nothing is going on any more: whoever watches the output sees all of it. */
        zx_out_idle();
    }
    int64_t until = w->timers_n > 0 ? w->timers[0]->until : ZX_NEVER;
    if (left) {
        int64_t soon = zx_steady_ns() + MOMENT;
        until = soon < until ? soon : until;
    }
    if (packs_later(w)) {
        /* `poll.waits` is positive: it stays counted, as with a timer. */
        until = w->round_at < until ? w->round_at : until;
    }
    /* It wakes up for `trim_at` too, but no task continues because of that: not counted. */
    bool for_good = until == ZX_NEVER;
    until = trim_at < until ? trim_at : until;
    zx_lock(&w->lock);
    bool sleeps = w->asleep;
    /* The `main` it put aside is ready, and the first thread comes for it. */
    if (sleeps && for_good && __atomic_load_n(&w->poll.waits, __ATOMIC_RELAXED) == 0 &&
        !w->main_held) {
        w->uncounted = true;
        zx_one_less();
    }
    zx_unlock(&w->lock);
    /* A poke that came earlier ends this at once; a late one only makes us
     * look once more the next time. */
    zx_poll_wait(&w->poll, until);
    zx_lock(&w->lock);
    if (w->asleep) {
        rouse(w);
    }
    zx_unlock(&w->lock);
    if (left && !w->seeks) {
        /* It meant to look again soon. Something of its own may have come before that and goes
         * first: `loop` tells the others then. */
        w->seeks = true;
        __atomic_add_fetch(&seekers, 1, __ATOMIC_SEQ_CST);
    }
    if (lending) {
        wake_watcher();
    }
}

/* Continues with `to`; `ends`: nobody comes back to `from`. */
static void change(side *from, side *to, bool ends) {
#if defined(FOR_ASAN)
    __sanitizer_start_switch_fiber(ends ? NULL : &from->fake, to->bottom, to->size);
#endif
#if defined(FOR_TSAN)
    __tsan_switch_to_fiber(to->fiber, 0);
#endif
    (void)ends;
    zx_switch(&from->sp, to->sp);
#if defined(FOR_ASAN)
    __sanitizer_finish_switch_fiber(from->fake, NULL, NULL);
#endif
}

/* The first thing on a stack that `make_side` created; `from` is who was there. */
static void arrived(side *from) {
#if defined(FOR_ASAN)
    const void *bottom;
    size_t size;
    __sanitizer_finish_switch_fiber(NULL, &bottom, &size);
    if (from->size == 0) {
        from->bottom = bottom;
        from->size = size;
    }
#endif
    (void)from;
}

/* A side on the stack at `low`, which calls `zx_task_begin(arg)`. */
static void make_side(side *s, char *low, void *arg) {
    s->low = low;
    s->sp = zx_stack_make((uintptr_t)low + zx_set.stack, arg);
#if defined(FOR_ASAN)
    s->bottom = low;
    s->size = zx_set.stack;
#endif
#if defined(FOR_TSAN)
    s->fiber = __tsan_create_fiber(0);
#endif
}

#if defined(_WIN32)
/* Only addresses: `ready_stack` gives each stack its memory. */
static char *map_stacks(void) {
    return VirtualAlloc(NULL, (GUARD + zx_set.stack) * BATCH, MEM_RESERVE, PAGE_NOACCESS);
}

/* The memory a stack begins with, and the page that makes it grow. False: there is none. */
static bool ready_stack(char *low) {
    char *top = low + zx_set.stack, *limit = top - STACK_START;
    if (VirtualAlloc(limit, STACK_START, MEM_COMMIT, PAGE_READWRITE) == NULL) {
        return false;
    }
    if (VirtualAlloc(limit - 4096, 4096, MEM_COMMIT, PAGE_READWRITE | PAGE_GUARD) == NULL) {
        VirtualFree(limit, STACK_START, MEM_DECOMMIT);
        return false;
    }
    *zx_top_of((uintptr_t)top) = (zx_top){.limit = (uintptr_t)limit,
                                          .bottom = (uintptr_t)(low - STACK_BELOW),
                                          .spared = STACK_SPARED};
    return true;
}

static void cool_one(spare *f) {
    if (f->warm) {
        VirtualFree(f->low - STACK_BELOW, STACK_BELOW + zx_set.stack, MEM_DECOMMIT);
        f->warm = false;
    }
}
#else
static char *map_stacks(void) {
    size_t one = GUARD + zx_set.stack;
    int flags = MAP_PRIVATE | MAP_ANON;
#if defined(MAP_NORESERVE)
    flags |= MAP_NORESERVE;
#endif
    char *p = mmap(NULL, one * BATCH, PROT_READ | PROT_WRITE, flags, -1, 0);
    if (p == MAP_FAILED) {
        return NULL;
    }
    for (size_t i = 0; i < BATCH; i += 1) {
        if (mprotect(p + i * one, GUARD, PROT_NONE) != 0) {
            munmap(p, one * BATCH);
            return NULL;
        }
    }
    return p;
}

/* The memory of unused stacks goes back to the system, except for a
 * few kept for the next tasks. */
static void cool_one(spare *f) {
    if (f->warm) {
#if defined(__APPLE__)
        madvise(f->low, zx_set.stack, MADV_FREE);
#else
        madvise(f->low, zx_set.stack, MADV_DONTNEED);
#endif
        f->warm = false;
    }
}
#endif

static void cool(worker *w) {
    for (size_t i = 0; i + 4 < w->spares_n && w->spares_warm > 4; i += 1) {
        w->spares_warm -= w->spares[i].warm;
        cool_one(&w->spares[i]);
    }
}

static char *take_stack(worker *w) {
    if (w->spares_n > 0) {
        w->spares_n -= 1;
        spare *f = &w->spares[w->spares_n];
        w->spares_warm -= f->warm;
#if defined(_WIN32)
        if (!f->warm && !ready_stack(f->low)) {
            w->spares_n += 1;
            return NULL;
        }
#endif
#if defined(FOR_ASAN)
        /* What was around the variables of the previous task. */
        __asan_unpoison_memory_region(f->low, zx_set.stack);
#endif
        return f->low;
    }
    if (w->fresh_left == 0) {
        w->fresh = map_stacks();
        if (w->fresh == NULL) {
            return NULL;
        }
        w->fresh_left = BATCH;
    }
    char *low = w->fresh + GUARD;
#if defined(_WIN32)
    if (!ready_stack(low)) {
        return NULL;
    }
#endif
    w->fresh += GUARD + zx_set.stack;
    w->fresh_left -= 1;
    return low;
}

static void give_stack(worker *w, side *s) {
#if defined(FOR_TSAN)
    __tsan_destroy_fiber(s->fiber);
#endif
#if defined(_WIN32)
    zx_stack_left((uintptr_t)s->low + zx_set.stack, s->sp);
#endif
    if (w->spares_n == w->spares_room) {
        size_t room = w->spares_room > 0 ? w->spares_room * 2 : 64;
        spare *more = realloc(w->spares, room * sizeof *more);
        if (more == NULL) {
            zx_fatal("there is no memory for the list of stacks");
        }
        w->spares = more;
        w->spares_room = room;
    }
    spare *f = &w->spares[w->spares_n];
    *f = (spare){s->low, true};
    if (w->spares_warm >= 64) {
        cool_one(f);
    }
    w->spares_warm += f->warm;
    w->spares_n += 1;
}

/* -------------------------------------------------------------- timers */

static void timer_at(worker *w, int32_t i, zx_rest *r) {
    w->timers[i] = r;
    r->timer = i + 1;
}

/* `r` belongs at `i`, or nearer to the top, or further from it. */
static void timer_sift(worker *w, int32_t i, zx_rest *r) {
    while (i > 0 && w->timers[(i - 1) / 2]->until > r->until) {
        timer_at(w, i, w->timers[(i - 1) / 2]);
        i = (i - 1) / 2;
    }
    for (;;) {
        int32_t k = 2 * i + 1;
        if (k >= w->timers_n) {
            break;
        }
        if (k + 1 < w->timers_n && w->timers[k + 1]->until < w->timers[k]->until) {
            k += 1;
        }
        if (w->timers[k]->until >= r->until) {
            break;
        }
        timer_at(w, i, w->timers[k]);
        i = k;
    }
    timer_at(w, i, r);
}

static void timer_add(worker *w, zx_rest *r) {
    if (w->timers_n == w->timers_room) {
        int32_t room = w->timers_room > 0 ? w->timers_room * 2 : 64;
        zx_rest **more = realloc(w->timers, (size_t)room * sizeof *more);
        if (more == NULL) {
            zx_fatal("there is no memory for another timer");
        }
        w->timers = more;
        w->timers_room = room;
    }
    w->timers_n += 1;
    timer_sift(w, w->timers_n - 1, r);
}

static void timer_remove(worker *w, zx_rest *r) {
    int32_t i = r->timer - 1;
    r->timer = 0;
    w->timers_n -= 1;
    zx_rest *last = w->timers[w->timers_n];
    if (last != r) {
        timer_sift(w, i, last);
    }
}

/* The waits whose time has come are over. */
static void ring(worker *w) {
    int64_t now = zx_steady_ns();
    while (w->timers_n > 0 && w->timers[0]->until <= now) {
        zx_rest *r = w->timers[0];
        timer_remove(w, r);
        int32_t rests = ZX_RESTS;
        if (__atomic_compare_exchange_n(&r->taken, &rests, ZX_LATE, false, __ATOMIC_ACQ_REL,
                                        __ATOMIC_ACQUIRE)) {
            ready(w, r->task, false);
        }
    }
}

/* ------------------------------------------------------------- the loop */

/* `list`: `live` or `cold` of the worker. */
static void live_add(zx_task **list, zx_task *t) {
    t->live_prev = NULL;
    t->live_next = *list;
    if (*list != NULL) {
        (*list)->live_prev = t;
    }
    *list = t;
}

static void live_remove(worker *w, zx_task **list, zx_task *t) {
    if (w->look == t) {
        w->look = t->live_next;
    }
    if (t->live_prev != NULL) {
        t->live_prev->live_next = t->live_next;
    } else {
        *list = t->live_next;
    }
    if (t->live_next != NULL) {
        t->live_next->live_prev = t->live_prev;
    }
}

/* ------------------------------------------------- stacks that are put away */

/* A task that waits long to read from a connection needs only the used part of its
 * stack, [sp, top). That part is copied to the heap, and the memory of the whole
 * stack goes back to the system; the addresses remain reserved. Before the task runs
 * again the copy goes back to where it was, so every pointer into the stack is valid
 * again (`loop` is the only place that continues a task). Why this is safe:
 *
 * - Nobody else may use the stack meanwhile. What the poller, the timers and
 *   `zx_job_stop` touch is in the `zx_task` (`file`), which `zx_job_new` allocates on
 *   the heap: the mapping of a stack holds nothing of the runtime except frames. The
 *   C functions that a task calls run on the stack of the loop or of `main`. The
 *   program can lend its variables to tasks and threads only in a group, and blocks
 *   from an allocator that is a variable only in `with allocator(...)`: both pin the
 *   stack (`pins`).
 * - `at.sp` is what `zx_switch` saved: at and above it are the registers to preserve and
 *   all frames. Nothing below it is live: `zx_switch` was called, and a red zone below
 *   `sp` is only for a function that calls nothing.
 * - The stack of `main` is the thread's, and is never put away: the C functions that
 *   other tasks call run there too (`zx_task_on_thread`). */

/* `ZEX_RT_NOPACK`: for measuring with and without, not for programs. Any worker turns
 * it off for good if the system doesn't take the memory of a stack back (`pack`). */
static bool packs;
#if defined(_WIN32)
/* No stack is put away there so far. */
static bool may_pack(void) { return false; }
#else
static bool may_pack(void) { return __atomic_load_n(&packs, __ATOMIC_RELAXED); }
#endif
/* A round looks at all tasks of a worker, a few at a time. A task whose wait began
 * before the last round started is put away, so after one to two times this. */
#define PACK_EVERY ((int64_t)1000000000)
#define PACK_STEP 64
/* The tasks that can run wait for a step, so it also ends once it has read this many bytes. */
#define PACK_BYTES ((size_t)256 << 10)
/* Shuffling, one seed in three: no stack is put away when its task parks, only by
 * rounds, as in a normal program; the rounds follow each other without a pause, a few
 * tasks between two turns of the worker. So tasks continue, end and start in the middle
 * of a round, and a round finds tasks that are about to continue. The period has no
 * factor in common with that of `no_memory`: the two meet in seeds 9, 21, 33, ... */
static bool rounds;
/* More than this isn't worth the copy: little of it would be saved. */
#define PACK_MOST ((size_t)64 << 10)
/* Shuffling: at most this many stacks are barred with `mprotect`, since each one
 * creates two more mappings. The others are filled with BLANK, which has to be intact
 * at the end, but someone who only reads them goes unnoticed. While fewer than
 * BARRED_SURE are barred each one is; after that the dice choose (`bars`). */
#define BARRED_MOST 4096
#define BARRED_SURE 1024
#define BLANK 0xDDDDDDDDDDDDDDDDULL
static int32_t barred;

/* Whole words. With a sanitizer this isn't `memcpy`, which would trip over the marks
 * around the variables of the frames, and those have to stay as they are. */
#if defined(FOR_ASAN) || defined(FOR_TSAN)
__attribute__((noinline, no_sanitize_address, no_sanitize_thread)) static void
move_words(void *to, const void *from, size_t n) {
    volatile uint64_t *a = to;
    const volatile uint64_t *b = from;
    for (size_t i = 0; i < n / 8; i += 1) {
        a[i] = b[i];
    }
}
#else
static void move_words(void *to, const void *from, size_t n) { memcpy(to, from, n); }
#endif

__attribute__((noinline, no_sanitize_address, no_sanitize_thread)) static void
blank(char *at, size_t n) {
    volatile uint64_t *a = (volatile uint64_t *)(void *)at;
    for (size_t i = 0; i < n / 8; i += 1) {
        a[i] = BLANK;
    }
}

__attribute__((noinline, no_sanitize_address, no_sanitize_thread)) static bool
is_blank(const char *at, size_t n) {
    const volatile uint64_t *a = (const volatile uint64_t *)(const void *)at;
    for (size_t i = 0; i < n / 8; i += 1) {
        if (a[i] != BLANK) {
            return false;
        }
    }
    return true;
}

__attribute__((noinline, no_sanitize_address, no_sanitize_thread)) static void
zero_words(char *at, size_t words) {
    volatile uint64_t *a = (volatile uint64_t *)(void *)at;
    for (size_t i = 0; i < words; i += 1) {
        a[i] = 0;
    }
}

__attribute__((noinline, no_sanitize_address, no_sanitize_thread)) static bool
same_words(const void *one, const void *other, size_t words) {
    const volatile uint64_t *a = one, *b = other;
    for (size_t i = 0; i < words; i += 1) {
        if (a[i] != b[i]) {
            return false;
        }
    }
    return true;
}

/* A copy of a stack leaves out its long runs of zeros, mostly buffers that no message has
 * filled. In words of 8 bytes: how many parts it has, for each part where it begins and how
 * many words it has (`part`), and then the words of all parts. No parts: all words follow.
 * When shuffling, a plain copy of all words comes after that, for `take_back` to compare. */
#define GAP_LEAST 8
#define PARTS_MOST 32
/* 32 bits are enough for every word of a stack, also when shuffling, which puts away
 * those over PACK_MOST too: `zex.toml` accepts 256 MB at most (`stack` in manifest.rs),
 * and a debug build makes that four times as much (`settings_c`): 2^27 words. */
typedef struct part {
    uint32_t from, words;
} part;
_Static_assert(sizeof(part) == sizeof(uint64_t), "a part is one word");

/* The parts of the `n` words at `at`, and in `kept` how many words they have. 0: a
 * copy with parts would be no smaller, or there are too many. */
__attribute__((noinline, no_sanitize_address, no_sanitize_thread)) static size_t
parts_of(const void *at, size_t n, part *parts, size_t *kept) {
    const volatile uint64_t *a = at;
    size_t k = 0, from = 0, sum = 0;
    for (size_t i = 0; i <= n; i += 1) {
        size_t end = i;
        while (i < n && a[i] == 0) {
            i += 1;
        }
        /* `end` to `i` are zeros, and `i` isn't one, or is the end of everything. */
        if (i < n && i - end < GAP_LEAST) {
            continue;
        }
        if (i == n && i - end < GAP_LEAST) {
            end = n;
        }
        if (end > from) {
            if (k == PARTS_MOST) {
                return 0;
            }
            parts[k] = (part){(uint32_t)from, (uint32_t)(end - from)};
            k += 1;
            sum += end - from;
        }
        from = i;
    }
    *kept = sum;
    return k + sum < n ? k : 0;
}

/* A copy of the `n` words at `at`; NULL: there is no memory for it. `whole`:
 * with the plain copy behind it. */
static uint64_t *put_by(const char *at, size_t n, bool whole) {
    part parts[PARTS_MOST];
    size_t kept = 0;
    size_t k = parts_of(at, n, parts, &kept);
    size_t size = 1 + (k == 0 ? n : k + kept);
    uint64_t *to = malloc((size + (whole ? n : 0)) * 8);
    if (to == NULL) {
        return NULL;
    }
    to[0] = k;
    uint64_t *next = to + 1 + k;
    if (k == 0) {
        move_words(next, at, n * 8);
    } else {
        memcpy(to + 1, parts, k * sizeof *parts);
    }
    for (size_t i = 0; i < k; i += 1) {
        move_words(next, at + (size_t)parts[i].from * 8, (size_t)parts[i].words * 8);
        next += parts[i].words;
    }
    if (whole) {
        move_words(to + size, at, n * 8);
    }
    return to;
}

/* Rewrites each of the `n` words at `at`, zeros included: we don't rely on what the
 * system returns for memory that was put away. Returns the size of the copy in bytes. */
static size_t take_back(char *at, size_t n, const uint64_t *copy, bool whole) {
    size_t k = (size_t)copy[0], done = 0;
    const uint64_t *next = copy + 1 + k;
    if (k == 0) {
        move_words(at, next, n * 8);
        next += n;
        done = n;
    }
    for (size_t i = 0; i < k; i += 1) {
        part p;
        memcpy(&p, copy + 1 + i, sizeof p);
        zero_words(at + done * 8, p.from - done);
        move_words(at + (size_t)p.from * 8, next, (size_t)p.words * 8);
        next += p.words;
        done = (size_t)p.from + p.words;
    }
    zero_words(at + done * 8, n - done);
    if (whole) {
        if (!same_words(at, next, n)) {
            zx_fatal("internal error: the stack of a task did not come back as it was");
        }
        next += n;
    }
    return (size_t)(next - copy) * 8;
}

/* How much of the stack of `t`, which is suspended, is in use. */
static size_t used(const zx_task *t) {
    return (size_t)(t->at.low + zx_set.stack - (char *)t->at.sp);
}

/* macOS may ask to try again. False: it failed, perhaps after doing a part. */
static bool advise(const zx_task *t, int how) {
    while (madvise(t->at.low, zx_set.stack, how) != 0) {
        if (zx_errno() != EAGAIN) {
            return false;
        }
    }
    return true;
}
/* macOS: MADV_FREE alone leaves the memory counted as the program's until
 * the system runs short of it. */
#if defined(__APPLE__)
#define GIVE_BACK MADV_FREE_REUSABLE
#else
#define GIVE_BACK MADV_DONTNEED
#endif

/* Shuffling: with one seed in four, one copy in eight finds no memory. The other seeds roll
 * no dice for it: their orders don't depend on this, and with them every stack goes. */
static bool no_memory(worker *w) { return chaos % 4 == 1 && roll(w) % 8 == 0; }

/* Shuffling: whether the next stack is barred. Depending on the seed the dice take
 * four to eight in eight, so that it isn't always the last tasks to come that are
 * left out; with eight in eight (seeds 3, 8, 13, ...) the limit is reached. */
static bool bars(worker *w) {
    if (__atomic_load_n(&barred, __ATOMIC_RELAXED) >= BARRED_SURE &&
        roll(w) % 8 >= 4 + (chaos + 1) % 5) {
        return false;
    }
    if (__atomic_add_fetch(&barred, 1, __ATOMIC_RELAXED) <= BARRED_MOST) {
        return true;
    }
    __atomic_sub_fetch(&barred, 1, __ATOMIC_RELAXED);
    return false;
}

/* Shuffling: for a stack that isn't barred. */
static void paint(const zx_task *t) {
    COUNT(C_PAINTED);
    blank(t->at.sp, used(t));
}

/* Puts away the stack of `t`, which is suspended at home. False: it is about to continue, or
 * there is no memory for the copy, or stacks are no longer put away; everything is as before. */
static bool pack(worker *w, zx_task *t) {
    if (!may_pack() || __atomic_load_n(&t->file.rest.taken, __ATOMIC_ACQUIRE) != ZX_RESTS) {
        return false;
    }
    char *sp = t->at.sp;
    size_t n = used(t);
    if (ZX_UNLIKELY(chaos != 0) && n % 8 != 0) {
        zx_fatal("internal error: the used part of a stack is not in whole words");
    }
    uint64_t *to = ZX_UNLIKELY(no_memory(w)) ? NULL : put_by(sp, n / 8, chaos != 0);
    if (to == NULL) {
        COUNT(C_NO_MEMORY);
        return false;
    }
    bool bar = ZX_UNLIKELY(chaos != 0) && bars(w);
    if ((bar || ZX_LIKELY(chaos == 0)) && !advise(t, GIVE_BACK)) {
        /* Memory that the program locked (`mlockall`) stays, and a copy beside it would only
         * take more: from now on no stack is put away. Part of this one may be gone already,
         * if only a page of it is locked. */
        __atomic_store_n(&packs, false, __ATOMIC_RELAXED);
        if (bar) {
            __atomic_sub_fetch(&barred, 1, __ATOMIC_RELAXED);
        }
        take_back(sp, n / 8, to, chaos != 0);
        free(to);
        return false;
    }
    live_remove(w, &w->live, t);
    live_add(&w->cold, t);
    t->packed = to;
    COUNT(C_PACKED);
    if (bar && mprotect(t->at.low, zx_set.stack, PROT_NONE) != 0) {
        bar = false;
        __atomic_sub_fetch(&barred, 1, __ATOMIC_RELAXED);
    }
    t->barred = bar;
    if (ZX_UNLIKELY(chaos != 0) && !bar) {
        paint(t);
    }
    return true;
}

/* Restores the stack of `t` to what it was. */
static void unpack(worker *w, zx_task *t) {
    char *sp = t->at.sp;
    size_t n = used(t);
    if (t->barred) {
        if (mprotect(t->at.low, zx_set.stack, PROT_READ | PROT_WRITE) != 0) {
            zx_fatal("the system does not give back the stack of a task");
        }
        t->barred = false;
        __atomic_sub_fetch(&barred, 1, __ATOMIC_RELAXED);
    } else if (ZX_UNLIKELY(chaos != 0) && !is_blank(sp, n)) {
        zx_fatal("internal error: the stack of a task was changed while it was put away");
    }
#if defined(__APPLE__)
    advise(t, MADV_FREE_REUSE);
#endif
    if (ZX_UNLIKELY(chaos != 0)) {
        /* Otherwise a zero that `take_back` fails to write would go unnoticed: the pages are
         * zero on Linux, and on macOS mostly as they were. */
        blank(sp, n);
    }
    w->given += take_back(sp, n / 8, t->packed, chaos != 0);
    free(t->packed);
    t->packed = NULL;
    live_remove(w, &w->cold, t);
    live_add(&w->live, t);
    COUNT(C_UNPACKED);
}

/* `w` has tasks waiting for files, and one may be due in a later round. That is ruled
 * out only if the last round left none and nothing has run since. */
static bool packs_later(const worker *w) {
    return may_pack() && __atomic_load_n(&w->poll.waits, __ATOMIC_RELAXED) > 0 &&
           (w->look != NULL ||
            ST_BEAT(__atomic_load_n(&w->state, __ATOMIC_RELAXED)) != w->clean);
}

/* Groups are open in `t`, which has `rests` set. This may only be asked then: `pins`
 * is in the context, and a thread of `rt.blocking` that runs a part of the task
 * writes it as well, but during that the task is waiting for the thread and not for
 * a file (`rests` is 0). So while `rests` is set nobody writes it, and the switch or
 * the worker's lock that brought the task here came after the last write. */
static bool pinned(const zx_task *t) { return t->run->pins > 0; }

/* Freed copies stay with `malloc`, which only returns memory from the end of its
 * heap. A worker that finds nothing to do returns them once there are enough; at
 * least a second must pass between two of these in the whole program. During it this
 * worker's tasks wait, and anyone who allocates may. `ZEX_RT_NOTRIM`: for measuring
 * with and without, not for programs. Without glibc only shuffling gets here, and
 * calls nothing: that way the tests see on every system when it would. */
#define TRIM_LEAST ((int64_t)4 << 20)
static bool trims;
static int64_t given;
/* Shuffling: a smaller amount, and sooner again. */
static int64_t trim_least = TRIM_LEAST, trim_every = PACK_EVERY;

/* What this worker freed counts for everyone: at the end of a round, and before it
 * sleeps, since there is no further round once all its connections are closed. */
static void tell_given(worker *w) {
    if (w->given > 0) {
        __atomic_add_fetch(&given, (int64_t)w->given, __ATOMIC_RELAXED);
        w->given = 0;
    }
}

/* `ZEX_RT_TRIMS`: a file that gets a line after each call of `malloc_trim`, since a
 * server is mostly killed: how many there were, how long this one took, the longest
 * and the total, in ns. NULL: no clock is read for it. */
static const char *trim_log;
static void tell_trim(int64_t ns) {
    /* Only one at a time gets here. */
    static int64_t n, longest, all;
    n += 1;
    longest = ns > longest ? ns : longest;
    all += ns;
    char line[160];
    int k = snprintf(line, sizeof line, "trims %lld this %lld longest %lld all %lld\n",
                     (long long)n, (long long)ns, (long long)longest, (long long)all);
    int fd = open(trim_log, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0644);
    if (fd >= 0) {
        ssize_t w = write(fd, line, (size_t)k);
        (void)w;
        close(fd);
    }
}

static void trim_now(void) {
    COUNT(C_TRIMS);
    int64_t from = trim_log != NULL ? zx_steady_ns() : 0;
#if defined(__GLIBC__)
    malloc_trim(0);
#endif
    if (ZX_UNLIKELY(trim_log != NULL)) {
        tell_trim(zx_steady_ns() - from);
    }
}

/* `w` has nothing to do. Returns when it has to come here again; ZX_NEVER: not for this. */
static int64_t trim(worker *w) {
    /* When the next one may run; ZX_NEVER while one is running. */
    static int64_t next;
    if (!trims) {
        return ZX_NEVER;
    }
    tell_given(w);
    if (__atomic_load_n(&given, __ATOMIC_RELAXED) < trim_least || mail(w)) {
        return ZX_NEVER;
    }
    int64_t now = zx_steady_ns(), at = __atomic_load_n(&next, __ATOMIC_ACQUIRE);
    if (at != ZX_NEVER && now < at) {
        return at;
    }
    if (at == ZX_NEVER || !__atomic_compare_exchange_n(&next, &at, ZX_NEVER, false,
                                                       __ATOMIC_RELAXED, __ATOMIC_RELAXED)) {
        return now + trim_every;
    }
    __atomic_store_n(&given, 0, __ATOMIC_RELAXED);
    trim_now();
    __atomic_store_n(&next, zx_steady_ns() + trim_every, __ATOMIC_RELEASE);
    return ZX_NEVER;
}

/* Looks at the next few tasks. True: the round has more. */
static bool pack_some(worker *w) {
    if (w->look == NULL) {
        int64_t now = zx_steady_ns();
        if (now < w->round_at) {
            return false;
        }
        w->round_at = now + (ZX_UNLIKELY(rounds) ? 0 : PACK_EVERY);
        w->round_beat = ST_BEAT(__atomic_load_n(&w->state, __ATOMIC_RELAXED));
        w->later = false;
        w->tick = w->tick + 1 != 0 ? w->tick + 1 : 1;
        w->look = w->live;
    }
    int most = ZX_UNLIKELY(rounds) ? 1 + (int)(roll(w) % 8) : PACK_STEP;
    size_t bytes = 0;
    for (int i = 0; i < most && bytes < PACK_BYTES && w->look != NULL; i += 1) {
        zx_task *t = w->look;
        w->look = t->live_next;
        /* None of the three changes while it is suspended. */
        if (t->rests == 0 || pinned(t) || used(t) > PACK_MOST) {
            continue;
        }
        if (w->tick - t->rests < 2) {
            w->later = true;
            continue;
        }
        bytes += used(t);
        if (pack(w, t)) {
            COUNT(C_BY_ROUND);
        } else {
            w->later = true;
        }
    }
    if (w->look == NULL) {
        tell_given(w);
        if (!w->later) {
            w->clean = w->round_beat;
        }
    }
    return w->look != NULL;
}

/* The task that ran is done, and off its stack. */
static void bury(exec *e, worker *w) {
    zx_task *t = e->ended;
    e->ended = NULL;
    live_remove(w, &w->live, t);
    if (ZX_UNLIKELY(chaos != 0)) {
        /* A round that still looks at it crashes. */
        t->live_next = (zx_task *)16;
    }
    __atomic_store_n(&w->live_n, w->live_n - 1, __ATOMIC_RELAXED);
    give_stack(w, &t->at);
    zx_job_end(&t->j);
    __atomic_store_n(&w->died, w->died + 1, __ATOMIC_SEQ_CST);
    if (__atomic_load_n(&zx_ends, __ATOMIC_SEQ_CST)) {
        zx_lock(&all_ended.lock);
        zx_wait_wake((uint8_t *)&all_ended, 1);
        zx_unlock(&all_ended.lock);
    }
}

/* Gives a task its stack. From now on it stays here. */
static void birth(worker *w, zx_task *t) {
    char *low = take_stack(w);
    if (low == NULL) {
#if defined(__linux__)
        zx_fatal("there is no memory for the stack of another task; for many tasks at a time "
                 "Linux may need a higher vm.max_map_count");
#else
        zx_fatal("there is no memory for the stack of another task");
#endif
    }
    t->home = w;
    t->run = &t->j.r;
    t->run->task = t;
    t->run->stack_top = (uintptr_t)low + zx_set.stack;
    t->run->stack_low = (uintptr_t)low;
    make_side(&t->at, low, t);
    live_add(&w->live, t);
    __atomic_store_n(&w->live_n, w->live_n + 1, __ATOMIC_RELAXED);
}

static zx_task *take_unborn(worker *w) {
    if (__atomic_load_n(&w->unborn_n, __ATOMIC_RELAXED) == 0) {
        return NULL;
    }
    zx_lock(&w->lock);
    zx_task *t = take(&w->unborn);
    if (t != NULL) {
        __atomic_store_n(&w->unborn_n, w->unborn_n - 1, __ATOMIC_RELAXED);
    }
    zx_unlock(&w->lock);
    return t;
}

/* What others made ready, and the tasks coming back from away: those continue in
 * `in`, and so are no longer away. */
static void take_inbox(worker *w) {
    if (!mail(w)) {
        return;
    }
    zx_lock(&w->lock);
    queue got = w->inbox, back = w->back;
    set_first(&w->inbox, NULL);
    w->inbox.last = NULL;
    set_first(&w->back, NULL);
    w->back.last = NULL;
    zx_unlock(&w->lock);
    for (zx_task *t; (t = take_in(&got)) != NULL;) {
        ready(w, t, false);
    }
    for (zx_task *t; (t = take(&back)) != NULL;) {
        t->away = BACK;
        put(&w->ready, t);
    }
}

/* The first worker, while `main` is a task: only the first thread runs that. */
static inline bool is_main_worker(const worker *w) {
    return first_exec != NULL && w == workers[0];
}

__attribute__((noreturn)) static void loop(exec *e) {
    for (;;) {
        if (e->homing != NULL) {
            /* The task that ran here found its worker taken (also the first time `main`
             * waits, which starts this loop). */
            go_home(e);
        }
        worker *w = e->w;
        if (w == NULL) {
            if (!spare_wait(e)) {
                pthread_exit(NULL);
            }
            continue;
        }
        if (e->ended != NULL) {
            bury(e, w);
        }
        if (ZX_UNLIKELY(w->main_held) && __atomic_load_n(&w->recall, __ATOMIC_ACQUIRE)) {
            /* The first thread is waiting for `main` (`find_worker`). */
            w->main_held = false;
            __atomic_store_n(&w->recall, false, __ATOMIC_RELAXED);
            put_first(&w->ready, &main_task);
            COUNT(C_RECALL);
            let_go(e, w);
            continue;
        }
        if (ZX_UNLIKELY(chaos != 0) && lending && e != first_exec && !is_main_worker(w) &&
            roll_of(&e->dice) % 16 == 0) {
            /* For testing: tasks continue on another thread. */
            let_go(e, w);
            continue;
        }
        w->turns += 1;
        take_inbox(w);
        if (ZX_UNLIKELY(!w->swept && __atomic_load_n(&zx_ends, __ATOMIC_ACQUIRE))) {
            w->swept = true;
            for (zx_task *t = w->live; t != NULL; t = t->live_next) {
                zx_job_stop(&t->j);
            }
            for (zx_task *t = w->cold; t != NULL; t = t->live_next) {
                zx_job_stop(&t->j);
            }
        }
        if (w->timers_n > 0 && (w->ready.first == NULL || w->turns % 61 == 0)) {
            ring(w);
        }
        if ((w->ready.first == NULL || w->turns % 61 == 0) &&
            (__atomic_load_n(&w->poll.waits, __ATOMIC_RELAXED) > 0 ||
             __atomic_load_n(&w->poll.guests, __ATOMIC_RELAXED) > 0)) {
            zx_poll_wait(&w->poll, 0);
        }
        if (ZX_UNLIKELY(chaos != 0)) {
            mix(w, &w->ready);
            if (rounds && roll(w) % 2 == 0 && packs_later(w)) {
                pack_some(w);
            }
        }
        if (ZX_UNLIKELY(w->turns % 1024 == 0) && packs_later(w)) {
            pack_some(w);
        }
        /* Alternates, so that neither kind waits for all of the other. */
        zx_task *t = w->turns % 2 == 0 ? take_unborn(w) : NULL;
        if (t == NULL) {
            t = take(&w->ready);
        }
        if (t == NULL) {
            t = take_unborn(w);
        }
        if (t == NULL) {
            if (!packs_later(w) || !pack_some(w)) {
                look_around(w);
            }
            continue;
        }
        if (ZX_UNLIKELY(w->seeks)) {
            /* It was woken or started to look for tasks, and has one of its own. */
            w->seeks = false;
            seeks_no_more();
        }
        if (ZX_UNLIKELY(t == &main_task && e != first_exec)) {
            w->main_held = true;
            continue;
        }
        if (ZX_UNLIKELY(t->away != 0)) {
            if (t->away == AWAY) {
                zx_fatal("internal error: a task that is away was ready");
            }
            t->away = 0;
            /* It may be suspended without a new beat (`park`). */
            w->clean = UINT64_MAX;
            w->later = true;
        }
        if (t->home == NULL) {
            birth(w, t);
        }
        if (ZX_UNLIKELY(t->packed != NULL)) {
            unpack(w, t);
        }
        zx_here = &t->run->c;
        e->streak = 0;
        change(&e->loop, &t->at, false);
        zx_here = NULL;
        /* Shuffling: every stack that may be put away is, at once, except with `rounds`. Not
         * `t` when it goes home: another thread may have it already, and it isn't waiting. */
        if (ZX_UNLIKELY(chaos != 0) && !rounds && may_pack() && e->homing == NULL &&
            e->ended == NULL && t->rests != 0) {
            if (pinned(t)) {
                COUNT(C_PINNED);
            } else {
                pack(w, t);
            }
        }
    }
}

/* Where every stack of this file begins; `arg` is NULL for a loop's stack. */
void zx_task_begin(void *arg);
void zx_task_begin(void *arg) {
    if (arg == NULL) {
        arrived(&main_task.at);
        loop(first_exec);
    }
    zx_task *t = arg;
    arrived(&ex_now()->loop);
    out(t);
    zx_job_run(&t->j);
    in(t);
    if (ZX_UNLIKELY(t->woke)) {
        zx_fatal("internal error: a task that ends was made ready");
    }
    exec *e = ex_now();
    e->ended = t;
    change(&t->at, &e->loop, true);
    zx_fatal("internal error: a task ran after its end");
}

/* Shuffling (`chaos`): now and then a spare thread takes the task's worker right here,
 * after the task has said where it waits and before it is suspended. That way all the
 * places that wait (channels, files, waits, `rt.blocking`, sleep) meet a wake that
 * comes while the task is away. Outside `in`: this only offers, and waits a moment. */
static void lend_now(zx_task *t) {
    exec *e = ex_now();
    worker *w = t->home;
    if (roll_of(&e->dice) % 8 != 0) {
        return;
    }
    uint64_t s = __atomic_load_n(&w->state, __ATOMIC_ACQUIRE);
    if (s != ST(ST_BEAT(s), e->id, IN_TASK)) {
        return;
    }
    offer(w, s);
    int64_t until = zx_steady_ns() + 100000;
    while (__atomic_load_n(&w->state, __ATOMIC_ACQUIRE) == s && zx_steady_ns() < until) {
        sched_yield();
    }
}

static void park(zx_rest *r) {
    zx_task *t = r->task;
    if (ZX_UNLIKELY(chaos != 0) && lending) {
        lend_now(t);
    }
    in(t);
    if (t->woke) {
        /* It was made ready while it was away. */
        COUNT(C_PARK_WOKE);
        t->woke = false;
        out(t);
        return;
    }
    worker *w = t->home;
    if (r->until != ZX_NEVER) {
        timer_add(w, r);
    }
    t->rests = r == &t->file.rest && t->file.packs && t != &main_task ? w->tick : 0;
    change(&t->at, &ex_now()->loop, false);
    t->rests = 0;
    if (r->timer != 0) {
        timer_remove(w, r);
    }
    out(t);
}

/* Lets every other task that can run go first. */
void zx_task_yield(void) {
    zx_task *t = zx_run_here()->task;
    if (t == NULL) {
        sched_yield();
        return;
    }
    in(t);
    if (ZX_UNLIKELY(t->woke)) {
        zx_fatal("internal error: a task that does not rest was made ready");
    }
    put(&t->home->ready, t);
    change(&t->at, &ex_now()->loop, false);
    out(t);
}

#if defined(FOR_ASAN)
typedef struct visit {
    void (*f)(void *);
    void *arg;
    side *from, *there;
} visit;

static void visited(void *arg) {
    visit *v = arg;
    /* Above the frames suspended on this stack, and with what ASan has for them:
     * something new for each call would stay behind, up to some megabytes each time. */
    __sanitizer_finish_switch_fiber(v->there->fake, NULL, NULL);
    v->f(v->arg);
    __sanitizer_start_switch_fiber(&v->there->fake, v->from->bottom, v->from->size);
}
#endif

void zx_task_on_thread(void (*f)(void *), void *arg) {
    zx_run *run = zx_run_here();
    zx_task *t = run->task;
    if (t == NULL || t == &main_task) {
        f(arg);
        return;
    }
    /* Whoever has that stack is suspended: the loop, or on the first thread `main`. */
    exec *e = ex_now();
    side *there = e == first_exec ? &main_task.at : &e->loop;
    uintptr_t top = run->stack_top, low = run->stack_low;
    /* What C calls waits the way a thread does: the C frames can't leave the stack. */
    run->task = NULL;
    run->apart = true;
    run->stack_top = e->thread_top;
    run->stack_low = e->thread_low;
#if defined(FOR_TSAN)
    __tsan_switch_to_fiber(there->fiber, 0);
#endif
#if defined(FOR_ASAN)
    visit v = {f, arg, &t->at, there};
    __sanitizer_start_switch_fiber(&t->at.fake, there->bottom, there->size);
    zx_call_on(&v, visited, there->sp);
    __sanitizer_finish_switch_fiber(t->at.fake, NULL, NULL);
#else
    zx_call_on(arg, f, there->sp);
#endif
#if defined(FOR_TSAN)
    __tsan_switch_to_fiber(t->at.fiber, 0);
#endif
    run->task = t;
    run->apart = false;
    run->stack_top = top;
    run->stack_low = low;
}

zx_poller *zx_poller_here(void) {
    zx_task *t = zx_run_here()->task;
    return t != NULL ? &t->home->poll : NULL;
}

zx_file_wait *zx_file_wait_of(struct zx_task *t) { return &t->file; }

/* A task that never has to wait, because there is always something for it to read,
 * would keep the others from running, and wouldn't hear that it has to end. */
static void io_turn(void) {
    if (zx_run_here()->task != NULL && ++ex_now()->streak >= 64) {
        zx_wait_point();
        zx_task_yield();
        zx_wait_point();
    }
}

/* The task continues without what it looked for. What is ready goes first; timers,
 * files and whoever waits for this thread (`main`) are only seen in the worker's
 * loop, so it goes there every 64th time in any case. */
static void else_turn(void) {
    zx_task *t = zx_run_here()->task;
    if (t == NULL) {
        return;
    }
    worker *w = t->home;
    if (__atomic_load_n(&w->ready.first, __ATOMIC_RELAXED) != NULL || mail(w) ||
        __atomic_load_n(&w->unborn_n, __ATOMIC_RELAXED) > 0 || ++ex_now()->streak >= 64) {
        zx_task_yield();
    }
}

static void shake(void) {
    exec *e = ex_now();
    if (chaos != 0 && e != NULL && zx_run_here()->task != NULL && roll_of(&e->dice) % 8 == 0) {
        zx_task_yield();
    }
}

/* ------------------------------------------------------- start and end */

#if defined(FOR_ASAN)
/* ASan knows the stack of a thread, and so does the system. */
static void own_stack(side *s) {
#if defined(__APPLE__)
    s->size = pthread_get_stacksize_np(pthread_self());
    s->bottom = (char *)pthread_get_stackaddr_np(pthread_self()) - s->size;
#else
    pthread_attr_t a;
    void *low;
    if (pthread_getattr_np(pthread_self(), &a) == 0) {
        pthread_attr_getstack(&a, &low, &s->size);
        s->bottom = low;
        pthread_attr_destroy(&a);
    }
#endif
}
#endif

static bool is_first_thread(void) {
#if defined(__APPLE__)
    return pthread_main_np() != 0;
#elif defined(_WIN32)
    /* No other thread without a number belongs to the program (zex_ctx.h). */
    return zx_run_here()->id == 0 && zx_run_here()->counted;
#else
    return getpid() == (pid_t)syscall(SYS_gettid);
#endif
}

static worker *new_worker(void) {
    void *p;
#if defined(_WIN32)
    p = _aligned_malloc(sizeof(worker), 64);
    if (p == NULL) {
        return NULL;
    }
#else
    if (posix_memalign(&p, 64, sizeof(worker)) != 0) {
        return NULL;
    }
#endif
    worker *w = memset(p, 0, sizeof *w);
    if (!zx_poll_open(&w->poll)) {
        free(w);
        return NULL;
    }
    w->dice = (chaos + (uint64_t)workers_n + 1) * 0x9E3779B97F4A7C15ULL;
    w->tick = 1;
    return w;
}

/* `workers_lock` is held, or there is no other thread yet. */
static exec *new_exec(worker *w) {
    if (execs_n == 2 * MOST_WORKERS) {
        return NULL;
    }
    exec *e = calloc(1, sizeof *e);
    if (e == NULL) {
        return NULL;
    }
    e->w = w;
    e->id = execs_n;
    e->dice = (chaos + (uint64_t)execs_n + 7) * 0xD1B54A32D192ED03ULL;
    pthread_cond_init(&e->cv, NULL);
    execs[execs_n] = e;
    execs_n += 1;
    if (w != NULL) {
        w->state = ST(0, e->id, ACTIVE);
    }
    return e;
}

static void *thread_main(void *arg) {
    exec *e = arg;
    ex_tl = e;
    zx_fp_default();
    /* Not before it is in the list. */
    zx_lock(&workers_lock);
    zx_unlock(&workers_lock);
#if defined(FOR_TSAN)
    e->loop.fiber = __tsan_get_current_fiber();
#endif
#if defined(FOR_ASAN)
    own_stack(&e->loop);
#endif
    e->thread_top = (uintptr_t)__builtin_frame_address(0) + 4096;
    e->thread_low = e->thread_top - WORKER_STACK;
    zx_watch_thread();
    loop(e);
}

static bool start_thread(exec *e) {
    pthread_attr_t a;
    pthread_attr_init(&a);
    pthread_attr_setdetachstate(&a, e->joins ? PTHREAD_CREATE_JOINABLE : PTHREAD_CREATE_DETACHED);
    pthread_attr_setstacksize(&a, WORKER_STACK);
    /* Code of the program runs here too, called by C (`zx_task_on_thread`). */
    pthread_attr_setguardsize(&a, GUARD);
    bool ok = pthread_create(&e->thread, &a, thread_main, e) == 0;
    pthread_attr_destroy(&a);
    return ok;
}

/* One more worker with its thread, which starts as a seeker. None if the system refuses:
 * then the existing ones have to do. */
static void start_worker(void) {
    bool failed = false;
    zx_lock(&workers_lock);
    int32_t n = workers_n;
    worker *w = n < __atomic_load_n(&workers_max, __ATOMIC_RELAXED) ? new_worker() : NULL;
    exec *e = w != NULL ? new_exec(w) : NULL;
    if (e != NULL) {
        w->seeks = true;
        __atomic_add_fetch(&seekers, 1, __ATOMIC_SEQ_CST);
        zx_one_more();
        if (start_thread(e)) {
            workers[n] = w;
            __atomic_store_n(&workers_n, n + 1, __ATOMIC_RELEASE);
            /* It starts awake, not through `look_around`: the watcher may have
             * seen all the others asleep. */
            if (lending) {
                wake_watcher();
            }
        } else {
            failed = true;
            __atomic_sub_fetch(&zx_active, 1, __ATOMIC_SEQ_CST);
            __atomic_store_n(&workers_max, n, __ATOMIC_RELAXED);
            execs_n -= 1;
            free(e);
            zx_poll_close(&w->poll);
            free(w);
        }
    } else if (n > 0) {
        /* There is no memory or no file for it. */
        __atomic_store_n(&workers_max, n, __ATOMIC_RELAXED);
        if (w != NULL) {
            zx_poll_close(&w->poll);
            free(w);
        }
    }
    zx_unlock(&workers_lock);
    if (failed) {
        seeks_no_more();
    }
}

/* A thread without a worker, for one that is stuck: at most one per worker. None if
 * the system refuses: then nothing is lent. */
static void start_spare(void) {
    zx_lock(&workers_lock);
    if (spares_made < __atomic_load_n(&workers_max, __ATOMIC_RELAXED)) {
        exec *e = new_exec(NULL);
        if (e != NULL) {
            e->joins = true;
        }
        if (e != NULL && start_thread(e)) {
            /* `after_main` reads it without the lock. */
            __atomic_fetch_add(&spares_made, 1, __ATOMIC_RELAXED);
        } else {
            /* Nothing is lent this time; the watcher offers again. */
            __atomic_add_fetch(&spares_failed, 1, __ATOMIC_RELAXED);
            COUNT(C_NO_THREAD);
            if (e != NULL) {
                execs_n -= 1;
                pthread_cond_destroy(&e->cv);
                free(e);
            }
        }
    }
    zx_unlock(&workers_lock);
}

/* How many tasks aren't done. `died` is read first, so it is never too few. */
static int64_t count_tasks(void) {
    int64_t n = 0;
    int32_t k = __atomic_load_n(&workers_n, __ATOMIC_ACQUIRE);
    for (int32_t i = 0; i < k; i += 1) {
        n -= __atomic_load_n(&workers[i]->died, __ATOMIC_SEQ_CST);
    }
    for (int32_t i = 0; i < k; i += 1) {
        n += __atomic_load_n(&workers[i]->begun, __ATOMIC_SEQ_CST);
    }
    return n + __atomic_load_n(&begun_outside, __ATOMIC_SEQ_CST);
}

/* Not affected by what the program sets later. NULL: there is none. */
static char *setting(const char *name) {
    zx_env_lock(true);
    const char *s = getenv(name);
    char *copy = s != NULL ? strdup(s) : NULL;
    zx_env_lock(false);
    return copy;
}

/* For `write_counts`; `begin` reads the settings. At the end the program may be stopping in the
 * middle of `env.get`, with the lock of the environment already held by whoever ends it. */
static char *counts_path, *counts_workers, *counts_seed;

/* Appends one line of `counts` to the file `ZEX_RT_COUNTS` names. A single `write`,
 * so the lines of programs that end together don't mix. */
static void write_counts(void) {
    /* `proc.exit` gets here while the other threads are running. */
    long long c[C_N];
    for (int i = 0; i < C_N; i += 1) {
        c[i] = __atomic_load_n(&counts[i], __ATOMIC_RELAXED);
    }
    /* Which run it is, so that a run that wrote no line can be named. Columns added later
     * come after it, since whoever reads the lines goes by column number. */
    char line[1024];
    int n = snprintf(line, sizeof line,
                     "%lld %lld %lld %lld %lld %lld %lld %lld %lld %lld %s %s %s "
                     "%lld %lld %lld %lld\n",
                     c[C_TAKEN], c[C_HOMED], c[C_WOKE], c[C_PARK_WOKE], c[C_IN_BACK], c[C_RECALL],
                     c[C_NO_THREAD], c[C_PACKED], c[C_UNPACKED], c[C_PINNED],
                     counts_workers != NULL ? counts_workers : "-",
                     counts_seed != NULL ? counts_seed : "-", zx_program,
                     c[C_NO_MEMORY], c[C_PAINTED], c[C_BY_ROUND], c[C_TRIMS]);
    if (n < 0) {
        return;
    }
    if ((size_t)n >= sizeof line) {
        n = (int)sizeof line - 1;
        line[n - 1] = '\n';
    }
    int fd = open(counts_path, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0644);
    if (fd >= 0) {
        ssize_t w = write(fd, line, (size_t)n);
        (void)w;
        close(fd);
    }
}

/* Spec §28: the tasks that are left are cancelled, and get some time to clean up. */
static void after_main(void) {
    __atomic_store_n(&zx_ends, true, __ATOMIC_SEQ_CST);
    int32_t n = __atomic_load_n(&workers_n, __ATOMIC_ACQUIRE);
    for (int32_t i = 0; i < n; i += 1) {
        worker *w = workers[i];
        zx_lock(&w->lock);
        bool sleeps = w->asleep;
        if (sleeps) {
            rouse(w);
        }
        zx_unlock(&w->lock);
        if (sleeps) {
            poke(w);
        }
    }
    int64_t until = zx_steady_ns() + zx_set.exit_grace;
    /* From here on the first thread runs no task: one that computes would keep it from
     * seeing that time is up. It waits as a thread, and a spare one has the worker. If
     * the system refuses one, it waits the way `main` always does. */
    zx_run *run = zx_run_here();
    bool apart = false;
    if (run->task == &main_task && count_tasks() > 0) {
        zx_task_give_up();
        apart = __atomic_load_n(&spares_made, __ATOMIC_RELAXED) > 0;
    }
    run->task = apart ? NULL : run->task;
    zx_lock(&all_ended.lock);
    while (count_tasks() > 0) {
        if (zx_wait_in(&all_ended, until, true) == ZX_LATE) {
            zx_tasks_left = true;
#ifndef ZX_RELEASE
            fprintf(stderr, "warning: %lld tasks did not end in time\n",
                    (long long)count_tasks());
#endif
            return;
        }
        zx_lock(&all_ended.lock);
    }
    zx_unlock(&all_ended.lock);
    if (apart) {
        /* The spare thread lets go of the worker, and can be joined. */
        run->task = &main_task;
        in(&main_task);
        out(&main_task);
    }
    end_watcher();
    end_spares();
}

/* 0, which is as if it were not set, for text that is no number; a number too large is the
 * largest one, and `most_workers` has its own limit. */
static int64_t number(const char *name) {
    zx_env_lock(true);
    const char *s = getenv(name);
    int64_t n = s != NULL ? zx_decimal(s) : 0;
    zx_env_lock(false);
    return n;
}

static bool is_set(const char *name) {
    char *s = setting(name);
    bool there = s != NULL;
    free(s);
    return there;
}

static int32_t most_workers(void) {
    int64_t n = number("ZEX_WORKERS");
    n = n > 0 ? n : zx_set.workers;
    n = n > 0 ? n : zx_cpus();
    return n < MOST_WORKERS ? (int32_t)n : MOST_WORKERS;
}

/* `zx_after_main` comes last: whoever sees it sees everything else. */
static void begin(void) {
    zx_tasks.park = park;
    zx_tasks.wake = wake;
    /* A thread that no task started may be looking at it right now, as with `shake`. */
    __atomic_store_n(&zx_tasks.give_up, zx_task_give_up, __ATOMIC_RELEASE);
    __atomic_store_n(&zx_tasks.turn, else_turn, __ATOMIC_RELEASE);
    chaos = (uint64_t)number("ZEX_RT_CHAOS");
    if (chaos != 0) {
        __atomic_store_n(&zx_tasks.shake, shake, __ATOMIC_RELEASE);
    }
    __atomic_store_n(&workers_max, most_workers(), __ATOMIC_RELAXED);
    /* `ZEX_RT_NOLEND`: for measuring with and without lending, not for programs. */
    lending = __atomic_load_n(&workers_max, __ATOMIC_RELAXED) > 1 &&
              !is_set("ZEX_RT_NOLEND");
    packs = !is_set("ZEX_RT_NOPACK");
    trims = !is_set("ZEX_RT_NOTRIM");
    trim_log = setting("ZEX_RT_TRIMS");
#if !defined(__GLIBC__)
    trims = trims && chaos != 0;
#endif
    rounds = chaos != 0 && chaos % 3 == 0;
    if (chaos != 0) {
        trim_least = 32768;
        trim_every = 20000000;
        /* Workers change threads all the time. */
        slice = 0;
        watch_every = 50000;
        counts_path = setting("ZEX_RT_COUNTS");
        if (counts_path != NULL) {
            counts_workers = setting("ZEX_WORKERS");
            counts_seed = setting("ZEX_RT_CHAOS");
            atexit(write_counts);
            __atomic_store_n(&zx_at_exit, write_counts, __ATOMIC_RELEASE);
        }
    }
    if (lending) {
        start_watcher();
    }
    __atomic_store_n(&zx_io.turn, io_turn, __ATOMIC_RELEASE);
    zx_poll_begin();
    __atomic_store_n(&zx_sleeper, zx_sleep_here, __ATOMIC_RELAXED);
    if (!is_first_thread()) {
        /* That thread could end before the tasks do. */
        start_worker();
        if (workers_n == 0) {
            zx_fatal("the system gives no thread, memory or file for the tasks");
        }
        __atomic_store_n(&zx_after_main, after_main, __ATOMIC_RELEASE);
        return;
    }
    worker *w = new_worker();
    exec *e = w != NULL ? new_exec(w) : NULL;
    char *low = e != NULL ? take_stack(w) : NULL;
    if (low == NULL) {
        zx_fatal("the system gives no memory or no file for the tasks");
    }
#if defined(FOR_TSAN)
    main_task.at.fiber = __tsan_get_current_fiber();
#endif
    zx_run *r = zx_run_here();
    main_task.run = r;
    main_task.home = w;
    e->thread_top = r->stack_top;
    e->thread_low = r->stack_low;
    r->task = &main_task;
    make_side(&e->loop, low, NULL);
    /* `main` is running. */
    w->cur = &main_task;
    w->state = ST(0, e->id, IN_TASK);
    first_exec = e;
    workers[0] = w;
    __atomic_store_n(&workers_n, 1, __ATOMIC_RELEASE);
    ex_tl = e;
    __atomic_store_n(&zx_after_main, after_main, __ATOMIC_RELEASE);
}

uint8_t *zx_task_start(uint8_t *f, uint8_t *g) {
    static pthread_once_t begun = PTHREAD_ONCE_INIT;
    pthread_once(&begun, begin);
    zx_task *t = (zx_task *)(void *)zx_job_new((const zx_fn *)(void *)f, sizeof(zx_task));
    if (t == NULL) {
        return NULL;
    }
    if (g != NULL) {
        zx_group_add(g, &t->j);
    }
    /* On the home worker of the task that starts it. A task that is away may start some
     * too, so another thread may have that worker. */
    exec *e = ex_now();
    zx_task *by = e != NULL ? zx_run_here()->task : NULL;
    worker *w = by != NULL ? by->home : e != NULL ? e->w : NULL;
    if (w != NULL) {
        __atomic_add_fetch(&w->begun, 1, __ATOMIC_SEQ_CST);
    } else {
        int64_t k = __atomic_fetch_add(&begun_outside, 1, __ATOMIC_SEQ_CST);
        w = workers[k % __atomic_load_n(&workers_n, __ATOMIC_ACQUIRE)];
    }
    zx_lock(&w->lock);
    bool sleeps = w->asleep;
    if (sleeps) {
        rouse(w);
    }
    put(&w->unborn, t);
    __atomic_store_n(&w->unborn_n, w->unborn_n + 1, __ATOMIC_RELAXED);
    zx_unlock(&w->lock);
    if (sleeps) {
        poke(w);
    } else {
        call_help();
    }
    return (uint8_t *)t;
}

int64_t zx_task_workers(void) {
    int32_t n = __atomic_load_n(&workers_max, __ATOMIC_RELAXED);
    return n > 0 ? n : most_workers();
}

/* For tests that find a stuck worker: prints to stderr what each worker and the spare
 * threads are doing now. Reads without locks: a picture, not a proof. */
void zx_task_dump(void);
void zx_task_dump(void) {
    static const char *const hows[] = {"active", "in task", "free", "?"};
    int32_t n = __atomic_load_n(&workers_n, __ATOMIC_ACQUIRE);
    int32_t asleep = 0;
    pthread_mutex_lock(&spare_mu);
    for (const exec *e = spares_top; e != NULL; e = e->next_spare) {
        asleep += 1;
    }
    bool first = first_asleep;
    pthread_mutex_unlock(&spare_mu);
    fprintf(stderr,
            "rt: %d workers, %d threads (%d spare made, %d spare asleep, first asleep %d), "
            "watcher %s, asleep %d (last slept with %d sleepers of %d), slow %d, %d sleepers, "
            "slice %lld ns, watch every %lld ns\n",
            n, execs_n, spares_made, asleep, first, watch_made ? "made" : "none",
            __atomic_load_n(&watch_asleep, __ATOMIC_RELAXED), watch_slept_on[0], watch_slept_on[1],
            __atomic_load_n(&watch_slow, __ATOMIC_RELAXED),
            __atomic_load_n(&sleepers, __ATOMIC_RELAXED), (long long)slice,
            (long long)watch_every);
    for (int32_t i = 0; i < n; i += 1) {
        worker *w = workers[i];
        uint64_t s = __atomic_load_n(&w->state, __ATOMIC_ACQUIRE);
        int32_t in = 0, back = 0;
        zx_lock(&w->lock);
        for (const zx_task *t = w->inbox.first; t != NULL; t = t->next_in) {
            in += 1;
        }
        for (const zx_task *t = w->back.first; t != NULL; t = t->next) {
            back += 1;
        }
        int32_t unborn = w->unborn_n;
        bool asleep_w = w->asleep;
        zx_unlock(&w->lock);
        fprintf(stderr,
                "rt: W%d %s by E%d beat %llu asleep %d inbox %d back %d unborn %d live %d "
                "offered %d recall %d main held %d\n",
                i, hows[ST_HOW(s)], ST_WHO(s), (unsigned long long)ST_BEAT(s), asleep_w, in, back,
                unborn, __atomic_load_n(&w->live_n, __ATOMIC_RELAXED),
                __atomic_load_n(&w->offered, __ATOMIC_RELAXED) != 0,
                __atomic_load_n(&w->recall, __ATOMIC_RELAXED), w->main_held);
    }
}
