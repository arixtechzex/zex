/* Everything that can run at the same time: each thread and each task has a context,
 * and `ZX_CTX()` is the one that is running.
 *
 * Generated code includes this header in a program that starts threads or tasks, for
 * the statics of `lib/` that belong to a task. The runtime's own files define
 * ZX_RUNTIME and see the rest. A program with one thread has one context, and its
 * statics are ordinary variables. */
#ifndef ZEX_CTX_H
#define ZEX_CTX_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/* `@lang("ctx.<field>")` in `lib/`. All of them start out as zero. */
typedef struct zx_ctx {
    void *current, *steady, *at;
    uint64_t rand;
    bool rand_started;
    /* The `TaskLocal` values in effect here; see `lib/std/rt/job.zex`. */
    void *kept;
} zx_ctx;

/* The running context. A task may continue on another thread after a point where it
 * was suspended, so generated code never reads a thread variable to get it: a C
 * compiler may keep the address of one across a call. The value is the same for all
 * code of one task or thread wherever it runs, so the function is `const`, and the C
 * compiler may still ask once and keep the answer. */
zx_ctx *zx_ctx_now(void) __attribute__((const));
#define ZX_CTX() (zx_ctx_now())
#if defined(ZX_RUNTIME)
extern _Thread_local zx_ctx *zx_here;
#endif
/* The static of type T in the field `f`. */
#define ZX_OF_CTX(T, f) (*(T *)(void *)&ZX_CTX()->f)
/* A thread that C started runs a function of the program: it gets a context. */
/* For code of the program that C calls: creates a context if the thread has none,
 * and makes sure nobody leaves through C frames (spec §23): whatever waits in there
 * waits to its end, even in a task that is told to end. */
typedef struct zx_entry {
    struct zx_scope *floor;
    bool shut;
} zx_entry;
zx_entry zx_ctx_enter(void);
void zx_ctx_leave(zx_entry e);

#ifdef ZX_RUNTIME

#include <unwind.h>

#include <pthread.h>
#include <unwind.h>

/* The nearest place where a panic stops. */
struct zx_boundary;

/* `time.timeout`: a part of what a task or thread does has to be done by `until`
 * (steady ns). Lives in the frame of `zx_timeout`. */
typedef struct zx_scope {
    struct zx_scope *outer;
    int64_t until;
} zx_scope;
#define ZX_NEVER INT64_MAX

/* A context with what only the runtime knows. */
typedef struct zx_run {
    zx_ctx c;
    struct zx_boundary *boundary;
    /* `boundary` is on another stack: what a task called runs on the stack of the thread
     * (`zx_task_on_thread`), and the only way back from there is to return. */
    bool apart;
    bool panicking;
    /* The panic is reported to whoever waits, not printed. */
    bool quiet;
    /* The message of a quiet panic (malloc), and where it happened. */
    char *msg;
    int64_t msg_len;
    const char *loc;
    /* The message of the last panic `zx_catch` caught here, until `zx_caught_free`. */
    char *caught;
    int64_t caught_len;
    const char *caught_loc;
    /* Its stack: the top, and the lowest address it may reach (0: no known limit). */
    uintptr_t stack_top, stack_low;
    /* 0: the main thread, or one that C created. */
    int64_t id;
    /* It belongs to the program, and so is counted in `zx_active`. */
    bool counted;
    /* The task, if it is one. */
    struct zx_task *task;
    /* Leaving early. `scope` is the innermost limit. While frames are being cleaned up,
     * nothing outside of `floor` counts, and `shut` says that the end of the whole task
     * doesn't either: the code of a `defer` can wait like any other. */
    zx_scope *scope, *floor;
    bool shut;
    /* Somebody asked the task to end. Never reset. */
    bool cancelled;
    /* Why frames are being left: one of the scopes, or the run itself for the
     * whole task; NULL: a panic. */
    void *leaving;
    /* The current wait, which may be told to leave; guarded by `lock`. */
    int32_t lock;
    struct zx_rest *rest;
    /* A part of the task is running on a thread of its own (`rt.blocking`). */
    bool away;
    /* When woken it goes before the others (ZX_FIRST). */
    bool first;
    /* The message of a group that is gone, from `zx_job_group_end` to `zx_job_group_panic`.
     * Kept in the task, which may move to another thread in between. */
    char *left_msg;
    int64_t left_len;
    const char *left_loc;
    /* How many times others may use what is on the stack (`zx_pin`): until they are done
     * the stack stays where it is (`pack` in zex_task.c). */
    int32_t pins;
    /* How many `zx_catch` are running here: a panic is kept in `msg` for the innermost. */
    int32_t catching;
} zx_run;

/* The running context; created for a thread that has none yet. */
zx_run *zx_run_here(void);
/* Runs `f(arg)` up to the nearest boundary; false after a panic, and when a limit or
 * the end of the task is the reason to leave. Cleanup code can do this too: what
 * happens inside is separate from what is going on outside. */
bool zx_catch_in(void (*f)(void *), void *arg);
/* The same for a caller that doesn't handle a panic but passes it on: during the
 * cleanup of another panic it is the second one. */
bool zx_pass_in(void (*f)(void *), void *arg);
/* Leaves the frames up to the nearest boundary, silently. */
__attribute__((noreturn)) void zx_leave(void);
/* Gives this thread's signal handler a stack of its own (§13: every stack that runs
 * Zex code has a guard, and running into it ends the program cleanly). The result
 * goes to `zx_unwatch_thread` when the thread ends. */
void *zx_watch_thread(void);
void zx_unwatch_thread(void *alt);
/* Ends the program for a reason of the runtime, such as no room for a stack. */
__attribute__((noreturn, cold, noinline)) void zx_fatal(const char *why);
/* Called after `main`, for the tasks that are left. */
extern void (*zx_after_main)(void);
/* Some of them are still there: the program ends with `_exit`, so that they don't run
 * alongside what C libraries do at the end (`atexit`). */
extern bool zx_tasks_left;
/* What has to be done even if the program ends with `_exit` (a panic,
 * `os.exit`); not from a signal handler. */
extern void (*zx_at_exit)(void);
/* Calls it, if there is one. */
void zx_call_at_exit(void);
/* Called before every end of the program that isn't a panic (those do it themselves): under
 * `zex test` the main thread writes nothing after it, and its output about a test is complete. */
void zx_test_quits(int32_t code);
/* How the program was started (`argv[0]`), for the runtime's own messages. */
extern const char *zx_program;
/* `time.sleep`, once it can be more than a pause of the thread. */
extern void (*zx_sleeper)(int64_t ns);
void zx_sleep_here(int64_t ns);

/* ------------------------------------------------------------- waiting */

/* A lock for a few instructions, never held while something is suspended. */
void zx_lock(int32_t *l);
static inline void zx_unlock(int32_t *l) {
    __atomic_store_n(l, 0, __ATOMIC_RELEASE);
}

/* One wait: a task or thread stops until something happens. Several parties may
 * want to wake it: the first to change `taken` does, and only that one. It lives
 * in the waiter's frame, in a `zx_thread_rest`, or, when a task waits for a file,
 * in the task (`zx_file_wait`). */
typedef struct zx_rest {
    /* NULL: a thread, and this is the `r` of a `zx_thread_rest`. */
    struct zx_task *task;
    int32_t taken;
    /* The position in the worker's timers, from 1; 0: none. */
    int32_t timer;
    int64_t until;
} zx_rest;
/* `taken`, apart from the number of a waiter, which is positive. */
enum { ZX_RESTS = 0, ZX_LATE = -1, ZX_LEAVE = -2 };

/* A wait that may be of a thread, with what only a thread uses: a task only uses `r`. */
typedef struct zx_thread_rest {
    zx_rest r;
    /* For a thread: it was told, which is the last thing done to it. */
    bool told;
    pthread_mutex_t mutex;
    pthread_cond_t cond;
} zx_thread_rest;

/* Starts a wait of the task `t`, which is not a thread. */
static inline void zx_rest_start(zx_rest *r, struct zx_task *t) {
    r->task = t;
    r->taken = ZX_RESTS;
    r->timer = 0;
    r->until = ZX_NEVER;
}

/* An entry in a queue. `in` changes only under the queue's lock. */
typedef struct zx_waiter {
    struct zx_waiter *next, *prev;
    zx_rest *rest;
    /* What `taken` becomes when this one is woken. */
    int32_t is;
    bool in;
    /* For channels: the value to take or to fill, and whether that was done. */
    bool moved;
    void *slot;
} zx_waiter;

/* What a task needs to wait for one file (`wait_ready` in zex_poll.c). It is in the
 * task, not in its frame: the poller, the worker's timers and whoever tells the task to
 * end (`zx_job_stop`) touch it while the task is suspended, and nothing they touch may
 * be on the stack of a task suspended there. A task waits for one thing at a time, and
 * once the wait is over nobody holds either of the two any more (`zx_rest_wake`). */
typedef struct zx_file_wait {
    zx_rest rest;
    zx_waiter waiter;
    /* It waits to read from one connection, the only wait during which a task's stack may
     * be put away. Written by the task before it suspends. */
    bool packs;
} zx_file_wait;

/* The waiters for one thing, first come first. The lock guards the queue and what it
 * belongs to. `lib/std/sync.zex` knows the size. All zero: free and empty. A queue
 * that nobody waits in can be moved. */
typedef struct zx_waitq {
    int32_t lock;
    int32_t pad;
    zx_waiter *first, *last;
} zx_waitq;

/* For the caller, task or thread. */
zx_rest *zx_rest_begin(zx_thread_rest *s);
/* The queue is locked. */
void zx_wait_add(zx_waitq *q, zx_waiter *w, zx_rest *r, int32_t is);
void zx_wait_unlink(zx_waitq *q, zx_waiter *w);
/* The first waiter still waiting, which is now ours to wake; NULL: none. It stays as
 * it is until `zx_rest_wake(rest)`. */
zx_waiter *zx_wait_claim(zx_waitq *q);
/* Lets it continue. The caller has set `taken`; the wait is gone afterwards. */
void zx_rest_wake(zx_rest *r);
/* Stops until `r` is taken, or `until` comes (ZX_LATE), or the task has to leave
 * (ZX_LEAVE, after which `zx_task_point` does so). `firm`: it doesn't leave. */
int32_t zx_rest_here(zx_rest *r, int64_t until, bool firm);
/* Puts the caller at the end of `q`, which is locked, unlocks it and waits. The result
 * is positive if it was woken, otherwise that of `zx_rest_here`. */
int32_t zx_wait_in(zx_waitq *q, int64_t until, bool firm);

/* How many are doing something or will by themselves: threads that run or sleep for a
 * time, workers with something to do or a timer. Whoever wakes another one counts it
 * first. When nobody is left, they are all waiting for each other. A program with
 * functions that C can call has one more from the start, which never goes away: C may
 * have threads that will call them, and nobody can know. Such a thread itself isn't
 * counted, running or waiting. The build generates the file with the first number. */
extern int32_t zx_active;
void zx_one_less(void);
static inline void zx_one_more(void) {
    __atomic_add_fetch(&zx_active, 1, __ATOMIC_SEQ_CST);
}

/* ------------------------------------------------ what runs by itself */

struct zx_fn;

/* The part that a task and a thread of `std.thread` have in common. It has two owners:
 * whoever runs it, and the program's handle. */
typedef struct zx_job {
    zx_run r;
    /* The body, which belongs to the job: `code(env)`, and how to drop `env`. */
    void (*code)(void);
    void *env;
    const void *own;
    /* Guards what follows; holds those who wait for the end. */
    zx_waitq waiters;
    bool done, panicked, ended_early;
    /* The handle is gone. */
    bool alone;
    /* Somebody was told that it panicked. */
    bool told;
    /* The group it belongs to, which has a lock of its own. */
    struct zx_group *group;
    struct zx_job *group_next, *group_prev;
    /* It panicked, and its group still has it: the handle may ask for that. */
    bool over;
} zx_job;

/* Creates the job from the function value at `f`, which it takes over, with a new
 * number. `size`: of the type that begins with the job. NULL: out of memory. */
zx_job *zx_job_new(const struct zx_fn *f, size_t size);
/* Runs the body in the job's context, which is the running one. */
void zx_job_run(zx_job *j);
/* Marks the job as done and lets go of it: from then on only the handle,
 * if there is one, knows it. */
void zx_job_end(zx_job *j);
/* Asks the job, which is a task, to end. */
void zx_job_stop(zx_job *j);

/* How a task is suspended and woken: `zex_task.c` fills this in at the start, so that
 * a program that only has threads doesn't need the scheduler. */
typedef struct zx_sched {
    /* Suspends the running task, with a timer unless `r->until` is ZX_NEVER. */
    void (*park)(zx_rest *r);
    /* The task may still be about to suspend: it only continues after that. */
    void (*wake)(struct zx_task *t);
    /* For testing the scheduler: sometimes lets others go first. */
    void (*shake)(void);
    /* The task looked for something and continues without it (the `else` of a `select`):
     * it may do so forever, so others get their turn if there are any. */
    void (*turn)(void);
    /* `zx_wait_blocking` of a task. */
    int32_t (*blocking)(const struct zx_fn *f);
    /* The running task's thread will be stuck for long from here on, in C or because it
     * waits in something C called: a spare thread is to take over the worker now. */
    void (*give_up)(void);
} zx_sched;
extern zx_sched zx_tasks;
/* The program is ending, and so is every task. */
extern bool zx_ends;

/* `[runtime]` in `zex.toml` (spec §32.1): the build generates a file with
 * it for a program with tasks. */
typedef struct zx_settings {
    /* 0: as many as there are processors. */
    int32_t workers;
    int32_t blocking_threads;
    /* Of each task, in bytes; whole pages on every system. */
    size_t stack;
    /* How long tasks may continue after `main`, in ns. */
    int64_t exit_grace;
} zx_settings;
extern const zx_settings zx_set;

static inline void zx_shake(void) {
    void (*f)(void) = __atomic_load_n(&zx_tasks.shake, __ATOMIC_ACQUIRE);
    if (f != NULL) {
        f();
    }
}

#endif
#endif
