/* Files and sockets that a task waits for, and calls that may block a thread.
 *
 * Each worker has a poller, in which it also sleeps. A file is registered once, at the
 * first wait for it, with the poller of the worker where that happens: the task that reads
 * a connection most likely stays there. From then on the system reports each change from
 * "not ready" to "ready" (EPOLLET, EV_CLEAR). Such a change may come between the attempt
 * that found nothing and the wait, so each file has a number that every change increments:
 * a caller reads it before the attempt, and waits only if it is still the same.
 *
 * A thread that isn't a task has no poller: it waits with `poll`. */
#if defined(__APPLE__)
#define _DARWIN_C_SOURCE
#else
#define _GNU_SOURCE
#endif

#define ZX_RUNTIME
#include "zex_ctx.h"
#include "zex_rt.h"
#include "zex_wait.h"

#include <errno.h>
#include <limits.h>
#include <pthread.h>
#include <time.h>
#include <unistd.h>
#if defined(__APPLE__)
#include <sys/event.h>
#else
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/syscall.h>
#endif

typedef struct file {
    /* Those waiting to read and to write. The first one's lock guards `on` and `has`. */
    zx_waitq q[2];
    /* How often it became ready; changes under the lock of its queue. */
    uint32_t seen[2];
    /* A different one each time the file's number is reused: anything that arrives late
     * from the system is for a closed file. */
    uint32_t age;
    /* The poller that knows the file, or NULL, and for which of the two. */
    uint32_t has;
    zx_poller *on;
    /* `seen` + 1 at the last short read (`zx_dried`); 0: none. */
    uint32_t dry;
    /* A TCP connection (`zx_conn`): a short read is only recorded there. A read from a
     * Unix socket stops at a message with files in it, with more to read. */
    bool tcp;
    /* A connection of any kind, on every system (`zx_conn`). */
    bool conn;
    /* A short read says nothing about what is left, so `dry` never holds: the other end
     * closed or the connection failed (the end is still to come), or urgent data came (a
     * read stops at its mark, with more after it). */
    bool unsure;
} file;

/* The files by number, in pieces that are never freed. */
#define PIECE 1024
#define PIECES 4096
static file *files[PIECES];

static file *file_at(int32_t fd, bool make) {
    if (fd < 0 || fd >= PIECE * PIECES) {
        return NULL;
    }
    file **at = &files[fd / PIECE];
    file *p = __atomic_load_n(at, __ATOMIC_ACQUIRE);
    if (p == NULL) {
        if (!make || (p = calloc(PIECE, sizeof *p)) == NULL) {
            return NULL;
        }
        file *none = NULL;
        if (!__atomic_compare_exchange_n(at, &none, p, false, __ATOMIC_ACQ_REL,
                                         __ATOMIC_ACQUIRE)) {
            free(p);
            p = none;
        }
    }
    return &p[fd % PIECE];
}

/* ------------------------------------------------------------ the system */

#define MOST_EVENTS 256

/* A late event for a file closed since then may mark a new one with the same number:
 * that one then only tries once more than necessary. */
static void unsure(int32_t fd, uint32_t age) {
    file *f = file_at(fd, false);
    if (f != NULL && __atomic_load_n(&f->age, __ATOMIC_RELAXED) == age) {
        __atomic_store_n(&f->unsure, true, __ATOMIC_RELAXED);
    }
}

/* `fd` became ready for `what`, or has ended. */
static void ready(int32_t fd, uint32_t age, int what) {
    file *f = file_at(fd, false);
    if (f == NULL) {
        return;
    }
    zx_waitq *q = &f->q[what];
    zx_lock(&q->lock);
    if (__atomic_load_n(&f->age, __ATOMIC_RELAXED) == age) {
        __atomic_store_n(&f->seen[what], f->seen[what] + 1, __ATOMIC_RELEASE);
        /* All of them: one change may do for several, and those who find nothing wait again. */
        zx_wait_wake((uint8_t *)q, INT64_MAX);
    }
    zx_unlock(&q->lock);
}

#if defined(__APPLE__)

bool zx_poll_open(zx_poller *p) {
    p->fd = kqueue();
    if (p->fd < 0) {
        return false;
    }
    struct kevent e;
    EV_SET(&e, 0, EVFILT_USER, EV_ADD | EV_CLEAR, 0, 0, NULL);
    if (kevent(p->fd, &e, 1, NULL, 0, NULL) != 0) {
        close(p->fd);
        return false;
    }
    return true;
}

void zx_poll_close(zx_poller *p) { close(p->fd); }

void zx_poll_poke(zx_poller *p) {
    struct kevent e;
    EV_SET(&e, 0, EVFILT_USER, 0, NOTE_TRIGGER, 0, NULL);
    while (kevent(p->fd, &e, 1, NULL, 0, NULL) != 0 && zx_errno() == EINTR) {
    }
}

void zx_poll_wait(zx_poller *p, int64_t until) {
    struct kevent es[MOST_EVENTS];
    struct timespec t = {0, 0};
    if (until != 0 && until != ZX_NEVER) {
        int64_t ns = until - zx_steady_ns();
        ns = ns > 0 ? ns : 0;
        t.tv_sec = (time_t)(ns / 1000000000);
        t.tv_nsec = (long)(ns % 1000000000);
    }
    int n = kevent(p->fd, NULL, 0, es, MOST_EVENTS, until == ZX_NEVER ? NULL : &t);
    for (int i = 0; i < n; i += 1) {
        if (es[i].filter != EVFILT_USER) {
            if ((es[i].flags & (EV_EOF | EV_ERROR)) != 0) {
                unsure((int32_t)es[i].ident, (uint32_t)(uintptr_t)es[i].udata);
            }
            ready((int32_t)es[i].ident, (uint32_t)(uintptr_t)es[i].udata,
                  es[i].filter == EVFILT_WRITE ? ZX_OUT : ZX_IN);
        }
    }
}

/* 0, or the error. */
static int tell(zx_poller *p, int32_t fd, file *f, int what) {
    struct kevent e;
    EV_SET(&e, (uintptr_t)fd, what == ZX_OUT ? EVFILT_WRITE : EVFILT_READ, EV_ADD | EV_CLEAR, 0, 0,
           (void *)(uintptr_t)f->age);
    return kevent(p->fd, &e, 1, NULL, 0, NULL) != 0 ? zx_errno() : 0;
}

static void untell(zx_poller *p, int32_t fd, uint32_t has, bool closes) {
    /* Closing the file does it. */
    struct kevent e;
    for (int i = 0; i < 2 && !closes; i += 1) {
        if ((has & 1U << i) != 0) {
            EV_SET(&e, (uintptr_t)fd, i == ZX_OUT ? EVFILT_WRITE : EVFILT_READ, EV_DELETE, 0, 0,
                   NULL);
            kevent(p->fd, &e, 1, NULL, 0, NULL);
        }
    }
}

#else

static const uint32_t POKE = UINT32_MAX;

bool zx_poll_open(zx_poller *p) {
    p->fd = epoll_create1(EPOLL_CLOEXEC);
    p->poke = eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC);
    struct epoll_event e = {.events = EPOLLIN | EPOLLET, .data.u64 = POKE};
    if (p->fd >= 0 && p->poke >= 0 && epoll_ctl(p->fd, EPOLL_CTL_ADD, p->poke, &e) == 0) {
        return true;
    }
    zx_poll_close(p);
    return false;
}

void zx_poll_close(zx_poller *p) {
    if (p->fd >= 0) {
        close(p->fd);
    }
    if (p->poke >= 0) {
        close(p->poke);
    }
}

/* Nobody reads the number: each change of it is reported once. */
void zx_poll_poke(zx_poller *p) {
    uint64_t one = 1;
    while (write(p->poke, &one, sizeof one) < 0 && zx_errno() == EINTR) {
    }
}

static int epoll_until(int fd, struct epoll_event *es, int64_t until) {
    if (until == 0 || until == ZX_NEVER) {
        return epoll_wait(fd, es, MOST_EVENTS, until == 0 ? 0 : -1);
    }
    int64_t ns = until - zx_steady_ns();
    ns = ns > 0 ? ns : 0;
#if defined(SYS_epoll_pwait2)
    /* Linux 5.11: before that a wait has whole milliseconds. */
    static bool old;
    if (!__atomic_load_n(&old, __ATOMIC_RELAXED)) {
        struct timespec t = {.tv_sec = (time_t)(ns / 1000000000), .tv_nsec = (long)(ns % 1000000000)};
        long n = syscall(SYS_epoll_pwait2, fd, es, MOST_EVENTS, &t, NULL, (size_t)0);
        if (n >= 0 || (zx_errno() != ENOSYS && zx_errno() != EPERM)) {
            return (int)n;
        }
        __atomic_store_n(&old, true, __ATOMIC_RELAXED);
    }
#endif
    int64_t ms = (ns + 999999) / 1000000;
    return epoll_wait(fd, es, MOST_EVENTS, ms < INT_MAX ? (int)ms : INT_MAX);
}

void zx_poll_wait(zx_poller *p, int64_t until) {
    struct epoll_event es[MOST_EVENTS];
    int n = epoll_until(p->fd, es, until);
    for (int i = 0; i < n; i += 1) {
        uint32_t fd = (uint32_t)es[i].data.u64, age = (uint32_t)(es[i].data.u64 >> 32);
        uint32_t e = es[i].events;
        if (fd == POKE) {
            continue;
        }
        /* EPOLLPRI: urgent data. */
        if ((e & (EPOLLRDHUP | EPOLLPRI | EPOLLHUP | EPOLLERR)) != 0) {
            unsure((int32_t)fd, age);
        }
        if ((e & (EPOLLIN | EPOLLRDHUP | EPOLLPRI | EPOLLHUP | EPOLLERR)) != 0) {
            ready((int32_t)fd, age, ZX_IN);
        }
        if ((e & (EPOLLOUT | EPOLLHUP | EPOLLERR)) != 0) {
            ready((int32_t)fd, age, ZX_OUT);
        }
    }
}

static int tell(zx_poller *p, int32_t fd, file *f, int what) {
    uint32_t has = f->has | 1U << what;
    struct epoll_event e = {.events = EPOLLET, .data.u64 = (uint64_t)f->age << 32 | (uint32_t)fd};
    e.events |= (has & 1U << ZX_IN) != 0 ? EPOLLIN | EPOLLRDHUP | EPOLLPRI : 0;
    e.events |= (has & 1U << ZX_OUT) != 0 ? EPOLLOUT : 0;
    return epoll_ctl(p->fd, f->has != 0 ? EPOLL_CTL_MOD : EPOLL_CTL_ADD, fd, &e) != 0 ? zx_errno() : 0;
}

/* A program that was just started may still have the file for a moment, and then
 * closing it here doesn't end it. */
static void untell(zx_poller *p, int32_t fd, uint32_t has, bool closes) {
    struct epoll_event e = {0};
    (void)closes;
    if (has != 0) {
        epoll_ctl(p->fd, EPOLL_CTL_DEL, fd, &e);
    }
}

#endif

/* ------------------------------------------------------------ the waiting */

static uint32_t look(int32_t fd, int what) {
    file *f = file_at(fd, true);
    return f == NULL ? 0 : __atomic_load_n(&f->seen[what], __ATOMIC_ACQUIRE);
}

/* `tcp` isn't used on macOS, where no event reports urgent data. A read event has no
 * EV_OOBAND even when asked for, and EVFILT_EXCEPT comes with every message, not
 * only with urgent data (Darwin 25). */
static void conn(int32_t fd, bool tcp) {
    file *f = file_at(fd, true);
    if (f != NULL) {
        __atomic_store_n(&f->conn, true, __ATOMIC_RELAXED);
#if !defined(__APPLE__)
        __atomic_store_n(&f->tcp, tcp, __ATOMIC_RELAXED);
#endif
    }
    (void)tcp;
}

static void early(int32_t fd) {
    file *f = file_at(fd, true);
    if (f != NULL) {
        __atomic_store_n(&f->conn, true, __ATOMIC_RELAXED);
    }
}

static void dried(int32_t fd, uint32_t seen) {
    file *f = file_at(fd, false);
    if (f != NULL && __atomic_load_n(&f->tcp, __ATOMIC_RELAXED)) {
        __atomic_store_n(&f->dry, seen + 1, __ATOMIC_RELAXED);
    }
}

/* Every change after `seen` incremented it (EPOLLET, EV_CLEAR, and a file that isn't
 * registered yet is reported with what it has): the same number means nothing came. */
static bool dry(int32_t fd, uint32_t seen) {
    file *f = file_at(fd, false);
    return f != NULL && !__atomic_load_n(&f->unsure, __ATOMIC_RELAXED) && seen + 1 != 0 &&
           __atomic_load_n(&f->dry, __ATOMIC_RELAXED) == seen + 1;
}

/* Both queues of `f` are locked. */
static void let_go(int32_t fd, file *f, bool closes) {
    if (f->on != NULL) {
        untell(f->on, fd, f->has, closes);
        __atomic_store_n(&f->age, f->age + 1, __ATOMIC_RELAXED);
        __atomic_store_n(&f->has, 0, __ATOMIC_RELEASE);
        __atomic_store_n(&f->on, NULL, __ATOMIC_RELAXED);
    }
}

static void lock_both(file *f) {
    zx_lock(&f->q[0].lock);
    zx_lock(&f->q[1].lock);
}

static void unlock_both(file *f) {
    zx_unlock(&f->q[1].lock);
    zx_unlock(&f->q[0].lock);
}

/* The number is about to be free for another file, or belongs to a new one. */
static void forget(int32_t fd) {
    file *f = file_at(fd, false);
    if (f != NULL) {
        __atomic_store_n(&f->dry, 0, __ATOMIC_RELAXED);
        __atomic_store_n(&f->tcp, false, __ATOMIC_RELAXED);
        __atomic_store_n(&f->conn, false, __ATOMIC_RELAXED);
        __atomic_store_n(&f->unsure, false, __ATOMIC_RELAXED);
    }
    if (f == NULL || __atomic_load_n(&f->has, __ATOMIC_ACQUIRE) == 0) {
        return;
    }
    lock_both(f);
    let_go(fd, f, true);
    unlock_both(f);
}

/* A worker that computes for long doesn't look at its files: one that only a task of
 * another worker is waiting for moves there. */
static void come_here(int32_t fd, file *f, const zx_poller *here) {
    const zx_poller *on = __atomic_load_n(&f->on, __ATOMIC_RELAXED);
    if (on == NULL || on == here) {
        return;
    }
    lock_both(f);
    if (f->on != here && f->q[0].first == NULL && f->q[1].first == NULL) {
        let_go(fd, f, false);
    }
    unlock_both(f);
}

/* 0, or the error; `f->q[0]` isn't locked. */
static int32_t registered(int32_t fd, file *f, int what) {
    int e = 0;
    zx_lock(&f->q[0].lock);
    if ((f->has & 1U << what) == 0) {
        zx_poller *p = f->on != NULL ? f->on : zx_poller_here();
        e = tell(p, fd, f, what);
        if (e == 0) {
            __atomic_store_n(&f->on, p, __ATOMIC_RELAXED);
            __atomic_store_n(&f->has, f->has | 1U << what, __ATOMIC_RELEASE);
        }
    }
    zx_unlock(&f->q[0].lock);
    return -e;
}

/* The part of `wait_ready` after the files are known: `ws` has a waiter for each of
 * the `n`, and `r` is the wait of the task. */
static inline __attribute__((always_inline)) int32_t
wait_files(zx_run *run, zx_poller *here, file *const *fs, const uint32_t *seen, int n,
           int what, int64_t until, zx_rest *r, zx_waiter *ws) {
    zx_rest_start(r, run->task);
    int in = 0;
    /* The poller that hears about each: a file stays with it while somebody waits. */
    zx_poller *by[2] = {NULL, NULL};
    /* Whoever waits for the outside world continues by itself (`zx_active`). */
    bool mine = true;
    for (; in < n; in += 1) {
        file *f = fs[in];
        zx_lock(&f->q[what].lock);
        /* Or another task has just taken it to its worker, whose poller only hears about what
         * that task waits for: then all of this again. */
        bool same = f->seen[what] == seen[in] &&
                    (__atomic_load_n(&f->has, __ATOMIC_ACQUIRE) & 1U << what) != 0;
        if (same) {
            zx_wait_add(&f->q[what], &ws[in], r, in + 1);
            /* Written before `has`, possibly under the lock of the other queue (`registered`). */
            by[in] = __atomic_load_n(&f->on, __ATOMIC_RELAXED);
            if (by[in] != here) {
                mine = false;
                __atomic_add_fetch(&by[in]->guests, 1, __ATOMIC_RELAXED);
            }
        }
        zx_unlock(&f->q[what].lock);
        if (!same) {
            break;
        }
    }
    int32_t how = 1;
    bool rested = false;
    int32_t rests = ZX_RESTS;
    /* One became ready meanwhile. If another one has woken us, that wake has to arrive. */
    if (in == n || !__atomic_compare_exchange_n(&r->taken, &rests, 1, false, __ATOMIC_ACQ_REL,
                                                __ATOMIC_ACQUIRE)) {
        if (mine) {
            __atomic_add_fetch(&here->waits, 1, __ATOMIC_RELAXED);
        } else {
            zx_one_more();
        }
        how = zx_rest_here(r, until, in < n);
        rested = true;
        if (mine) {
            __atomic_sub_fetch(&here->waits, 1, __ATOMIC_RELAXED);
        } else {
            zx_one_less();
        }
    }
    run->first = false;
    for (int i = 0; i < in; i += 1) {
        if (by[i] != here) {
            __atomic_sub_fetch(&by[i]->guests, 1, __ATOMIC_RELAXED);
        }
        /* Whoever woke it took it out of the queue, and is done with the waiter (`zx_wait_in`). */
        if (rested && how == i + 1) {
            continue;
        }
        zx_lock(&fs[i]->q[what].lock);
        zx_wait_unlink(&fs[i]->q[what], &ws[i]);
        zx_unlock(&fs[i]->q[what].lock);
    }
    return how == ZX_LATE ? -ETIMEDOUT : how == ZX_LEAVE ? ZX_LEAVES : 0;
}

/* Two files (the pipes of a process, zex_os.c): their waiters are in this frame, which
 * is never the case when waiting for one file. */
__attribute__((noinline)) static int32_t wait_two(zx_run *run, zx_poller *here,
                                                  file *const *fs, const uint32_t *seen,
                                                  int what, int64_t until, zx_rest *r) {
    zx_waiter ws[2];
    return wait_files(run, here, fs, seen, 2, what, until, r, ws);
}

/* Waits for the first of up to two files. When it waits for one file, what others touch
 * while the task is suspended is in the task (`zx_file_wait`), not in this frame. */
static int32_t wait_ready(const int32_t *fds, const uint32_t *seen, int n, int what,
                          int64_t until) {
    zx_poller *here = zx_poller_here();
    if (here == NULL) {
        return zx_ready_thread(fds, n, what, until);
    }
    zx_run *run = zx_run_here();
    run->first = (what & ZX_FIRST) != 0;
    what &= ZX_OUT;
    file *fs[2];
    for (int i = 0; i < n; i += 1) {
        file *f = file_at(fds[i], true);
        fs[i] = f;
        if (f == NULL) {
            return -ENOMEM;
        }
        come_here(fds[i], f, here);
        if ((__atomic_load_n(&f->has, __ATOMIC_ACQUIRE) & 1U << what) == 0) {
            int32_t e = registered(fds[i], f, what);
            if (e != 0) {
                return e;
            }
        }
    }
    zx_file_wait *fw = zx_file_wait_of(run->task);
    fw->packs = n == 1 && what == ZX_IN && __atomic_load_n(&fs[0]->conn, __ATOMIC_RELAXED);
    if (n == 1) {
        return wait_files(run, here, fs, seen, 1, what, until, &fw->rest, &fw->waiter);
    }
    return wait_two(run, here, fs, seen, what, until, &fw->rest);
}

/* ------------------------------------------------------------ what blocks */

/* Threads for system calls that can't be made to wait elsewhere: files, host names,
 * `rt.blocking`. They are created when needed and go away after a while.
 *
 * Code of the program may wait in there for a task, and that task for a file. So
 * some of the threads only make system calls, which end by themselves, and if there
 * are none such a call blocks the worker: it always gets through. */
#define BLOCKING_STACK ((size_t)8 << 20)
#define BLOCKING_GUARD ((size_t)128 << 10)
#define BLOCKING_IDLE ((int64_t)10000000000)

typedef struct errand {
    struct errand *next;
    void (*f)(void *);
    void *arg;
    /* The task, if `f` is code of the program; NULL: it only calls the system. */
    zx_run *run;
    zx_rest *rest;
} errand;

static struct {
    pthread_mutex_t lock;
    pthread_cond_t more;
    /* [1]: code of the program. */
    struct {
        errand *first, *last;
        int32_t waiting;
    } q[2];
    /* `ours`: how many of them are running code of the program. */
    int32_t threads, idle, ours;
} pool = {.lock = PTHREAD_MUTEX_INITIALIZER};

/* How many threads the program's code may have at a time. */
static int32_t most_ours(void) {
    int32_t all = zx_set.blocking_threads, spared = all / 4;
    return all - (spared < 8 ? spared : 8);
}

/* The next thing to do for an idle thread. `pool` is locked. */
static errand *next_errand(void) {
    int k = pool.q[0].first != NULL ? 0 : 1;
    errand *e = pool.q[k].first;
    if (e == NULL || (k == 1 && pool.ours >= most_ours())) {
        return NULL;
    }
    pool.q[k].first = e->next;
    if (e->next == NULL) {
        pool.q[k].last = NULL;
    }
    pool.q[k].waiting -= 1;
    pool.ours += k;
    return e;
}

static void run_errand(errand *e, uintptr_t top, uintptr_t low) {
    zx_run *run = e->run;
    if (run == NULL) {
        e->f(e->arg);
        return;
    }
    /* The task itself is stopped meanwhile. What it waits for in here blocks this thread:
     * without `task` it is a thread like any other. */
    struct zx_task *task = run->task;
    uintptr_t old_top = run->stack_top, old_low = run->stack_low;
    run->task = NULL;
    run->away = true;
    run->stack_top = top;
    run->stack_low = low;
    zx_here = &run->c;
    e->f(e->arg);
    zx_here = NULL;
    run->task = task;
    run->away = false;
    run->stack_top = old_top;
    run->stack_low = old_low;
}

static void *errands(void *arg) {
    uintptr_t here = (uintptr_t)__builtin_frame_address(0);
    void *alt = zx_watch_thread();
    (void)arg;
    zx_fp_default();
    pthread_mutex_lock(&pool.lock);
    for (;;) {
        errand *e = next_errand();
        if (e == NULL) {
            int64_t until = zx_steady_ns() + BLOCKING_IDLE;
            pool.idle += 1;
            while ((e = next_errand()) == NULL && zx_steady_ns() < until) {
                zx_cond_wait(&pool.more, &pool.lock, until);
            }
            pool.idle -= 1;
            if (e == NULL) {
                break;
            }
        }
        bool ours = e->run != NULL;
        pthread_mutex_unlock(&pool.lock);
        run_errand(e, here + 4096, here - BLOCKING_STACK);
        /* The next one may be from another task. */
        zx_fp_default();
        /* `e` and the wait are in the frame of the task, which continues now. */
        zx_rest *r = e->rest;
        __atomic_store_n(&r->taken, 1, __ATOMIC_RELEASE);
        zx_rest_wake(r);
        zx_one_less();
        pthread_mutex_lock(&pool.lock);
        pool.ours -= ours;
    }
    pool.threads -= 1;
    pthread_mutex_unlock(&pool.lock);
    zx_unwatch_thread(alt);
    return NULL;
}

/* `pool` is locked. */
static void another(void) {
    pthread_attr_t a;
    pthread_t id;
    pthread_attr_init(&a);
    pthread_attr_setdetachstate(&a, PTHREAD_CREATE_DETACHED);
    int e = pthread_attr_setstacksize(&a, BLOCKING_STACK);
    e = e != 0 ? e : pthread_attr_setguardsize(&a, BLOCKING_GUARD);
    e = e != 0 ? e : pthread_create(&id, &a, errands, NULL);
    pthread_attr_destroy(&a);
    pool.threads += e == 0;
}

/* Calls `f(arg)` on one of the threads; the task is suspended until it is done, whatever
 * happens, as `arg` may be in its frame. Any other caller runs it right here. */
static void away(void (*f)(void *), void *arg, bool ours) {
    zx_run *run = zx_run_here();
    if (run->task == NULL) {
        f(arg);
        return;
    }
    zx_thread_rest s;
    errand e = {.f = f, .arg = arg, .run = ours ? run : NULL, .rest = zx_rest_begin(&s)};
    pthread_mutex_lock(&pool.lock);
    /* Not for one that has to wait for others of its kind anyway. */
    bool gets_one = !ours || pool.ours + pool.q[1].waiting < most_ours();
    if (gets_one && pool.q[0].waiting + pool.q[1].waiting >= pool.idle &&
        pool.threads < zx_set.blocking_threads) {
        another();
    }
    if (pool.threads == 0 || (!ours && pool.threads == pool.ours)) {
        /* The system refuses a thread, or all there may be are running code of the
         * program, which may be waiting for this: then it blocks this one. The system may
         * need more stack than a task has. */
        pthread_mutex_unlock(&pool.lock);
        if (ours) {
            f(arg);
        } else {
            zx_task_on_thread(f, arg);
        }
        return;
    }
    if (pool.q[ours].last != NULL) {
        pool.q[ours].last->next = &e;
    } else {
        pool.q[ours].first = &e;
    }
    pool.q[ours].last = &e;
    pool.q[ours].waiting += 1;
    zx_one_more();
    pthread_cond_signal(&pool.more);
    pthread_mutex_unlock(&pool.lock);
    zx_rest_here(e.rest, ZX_NEVER, true);
}

static void plain_away(void (*f)(void *), void *arg) { away(f, arg, false); }

typedef struct body {
    const zx_fn *f;
    bool ended;
} body;

static void call_fn(void *arg) {
    const zx_fn *f = arg;
    ((void (*)(void *))f->code)(f->env);
}

static void call_body(void *arg) {
    body *b = arg;
    b->ended = zx_pass_in(call_fn, (void *)(uintptr_t)b->f);
}

static int32_t blocking(const zx_fn *f) {
    body b = {f, false};
    zx_wait_point();
    away(call_body, &b, true);
    return b.ended ? 0 : 2;
}

/* Tasks and threads read standard input one after the other. */
static bool stdin_turn(bool on) {
    static zx_waitq q;
    static bool busy;
    zx_lock(&q.lock);
    while (on && busy) {
        if (zx_wait_in(&q, ZX_NEVER, false) == ZX_LEAVE) {
            return false;
        }
        zx_lock(&q.lock);
    }
    busy = on;
    if (!on) {
        zx_wait_wake((uint8_t *)&q, 1);
    }
    zx_unlock(&q.lock);
    return true;
}

void zx_poll_begin(void) {
    zx_cond_make(&pool.more);
    zx_tasks.blocking = blocking;
    zx_conn_early(early);
    __atomic_store_n(&zx_io.look, look, __ATOMIC_RELEASE);
    __atomic_store_n(&zx_io.forget, forget, __ATOMIC_RELEASE);
    __atomic_store_n(&zx_io.conn, conn, __ATOMIC_RELEASE);
    __atomic_store_n(&zx_io.dried, dried, __ATOMIC_RELEASE);
    __atomic_store_n(&zx_io.dry, dry, __ATOMIC_RELEASE);
    __atomic_store_n(&zx_io.away, plain_away, __ATOMIC_RELEASE);
    __atomic_store_n(&zx_io.stdin_turn, stdin_turn, __ATOMIC_RELEASE);
    __atomic_store_n(&zx_io.leave, zx_wait_point, __ATOMIC_RELEASE);
    __atomic_store_n(&zx_io.ready, wait_ready, __ATOMIC_RELEASE);
}
