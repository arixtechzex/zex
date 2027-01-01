/* See zex_rt.h. */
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

#include <ctype.h>
#include <errno.h>
#if defined(_WIN32)
#include <setjmp.h>
#include <unwind.h>
#else
#include <fcntl.h>
#include <ftw.h>
#include <poll.h>
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/random.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <time.h>
#if defined(__linux__)
#include <stdio_ext.h>
#include <ucontext.h>
#endif
#include <unistd.h>
#include <unwind.h>
#endif

/* ------------------------------------------------------------- output */

/* `SIGPIPE` is ignored: a pipe or connection that nobody reads any more is an
 * error for whoever writes to it, such as a server whose client has gone, and
 * doesn't end the program. Stdout and stderr are the exception: there it ends the
 * program, silently, with the exit code the signal would give. So
 * `program | head -1` stops, as it does with the system's programs, even if the
 * program writes with functions that don't report errors. */
#if defined(_WIN32)
/* There is no such signal on Windows: the same code as elsewhere. */
#define PIPE_GONE 141
#else
#define PIPE_GONE (128 + SIGPIPE)
#endif

/* Whether the error on a stream that was just reported means that. */
static bool pipe_gone(void) {
#if defined(_WIN32)
    return zx_w_pipe_gone();
#else
    return zx_errno() == EPIPE;
#endif
}

/* After an error on stdout or stderr. */
static void see_pipe(void) {
    if (pipe_gone()) {
        _exit(PIPE_GONE);
    }
}

static bool out_bytes(FILE *f, zx_str s) {
    return s.len <= 0 || fwrite(s.ptr, 1, (size_t)s.len, f) == (size_t)s.len;
}

#if defined(_WIN32)
/* The C library there has no streams that write line by line: stdout to a console would write
 * every piece by itself, or keep whole lines. So we do it ourselves (`begin_streams`). */
static bool out_lines;
static UINT was_page;

static bool line_out(FILE *f) { return !out_lines || f != stdout || fflush(f) == 0; }

/* Nothing here changes line ends, and a console takes and shows UTF-8. */
static void begin_streams(void) {
    zx_w_file f;
    bool shows = false;
    for (int fd = 0; fd < 3; fd += 1) {
        _setmode(fd, _O_BINARY);
        bool console = zx_w_get(fd, &f) && f.kind == ZX_W_CONSOLE;
        shows = shows || (console && fd > 0);
        out_lines = out_lines || (console && fd == 1);
    }
    if (out_lines) {
        setvbuf(stdout, NULL, _IOFBF, 1 << 13);
    }
    if (shows && GetConsoleOutputCP() != CP_UTF8) {
        was_page = GetConsoleOutputCP();
        SetConsoleOutputCP(CP_UTF8);
    }
}

/* The console belongs to others too, who may still count on what it was set to. */
static void end_streams(void) {
    if (was_page != 0) {
        SetConsoleOutputCP(was_page);
    }
}
#else
static bool line_out(FILE *f) {
    (void)f;
    return true;
}
static void end_streams(void) {}
#endif

void zx_out_flush(void) {
    if (ZX_UNLIKELY(fflush(stdout) != 0)) {
        see_pipe();
    }
}

void zx_out_idle(void) {
#if defined(__APPLE__)
    bool waits = stdout->_bf._base != NULL && stdout->_p > stdout->_bf._base;
#else
    bool waits = __fpending(stdout) > 0;
#endif
    if (waits && ftrylockfile(stdout) == 0) {
        zx_out_flush();
        funlockfile(stdout);
    }
}

void zx_print(zx_str s) {
    /* A line printed by one thread stays in one piece. */
    flockfile(stdout);
    if (ZX_UNLIKELY(!out_bytes(stdout, s) || putc_unlocked('\n', stdout) == EOF ||
                    !line_out(stdout))) {
        see_pipe();
    }
    funlockfile(stdout);
}

/* What was printed earlier comes out before the line on stderr. */
void zx_eprint(zx_str s) {
    bool gone = fflush(stdout) != 0 && pipe_gone();
    flockfile(stderr);
    if (!out_bytes(stderr, s) || putc('\n', stderr) == EOF || fflush(stderr) != 0) {
        see_pipe();
    }
    funlockfile(stderr);
    if (gone) {
        _exit(PIPE_GONE);
    }
}

/* ------------------------------------------------------------- panics */

/* Panics unwind the C stack with `_Unwind_ForcedUnwind`,
 * which runs the cleanup code of every frame on the way, up
 * to the nearest `zx_try`. */
typedef struct zx_boundary {
    jmp_buf jump;
    /* Where the stack of `zx_catch_in` is. The address of the boundary wouldn't do:
     * ASan may keep variables elsewhere. */
    uintptr_t frame;
#if defined(_WIN32)
    /* A panic came here. */
    volatile bool hit;
#endif
    struct zx_boundary *outer;
    struct _Unwind_Exception unwind;
} boundary;

/* Each thread has a context of its own; a task's is in its `zx_task`. */
static _Thread_local zx_run thread_run;
_Thread_local zx_ctx *zx_here;
void (*zx_after_main)(void);
bool zx_tasks_left;
void (*zx_at_exit)(void);

/* A thread that no task started may get here while the first task starts. */
void zx_call_at_exit(void) {
    void (*f)(void) = __atomic_load_n(&zx_at_exit, __ATOMIC_ACQUIRE);
    if (f != NULL) {
        f();
    }
}

const char *zx_program = "";
void (*zx_sleeper)(int64_t ns);
zx_io_calls zx_io;

/* Looked up again on each call: a task may continue on another thread after it was
 * suspended, and a C compiler may keep the address of a thread variable across a
 * call. The empty `asm` keeps it from assuming the function has no effects. */
__attribute__((noinline)) zx_run *zx_run_here(void) {
    __asm__ volatile("" ::: "memory");
    if (ZX_UNLIKELY(zx_here == NULL)) {
        zx_here = &thread_run.c;
    }
    return (zx_run *)zx_here;
}

/* `ZX_CTX()`: the same value for all code of a task or thread. */
__attribute__((noinline)) zx_ctx *zx_ctx_now(void) { return &zx_run_here()->c; }

zx_entry zx_ctx_enter(void) {
    zx_run *r = zx_run_here();
    zx_entry e = {r->floor, r->shut};
    r->floor = r->scope;
    r->shut = true;
    return e;
}

void zx_ctx_leave(zx_entry e) {
    zx_run *r = zx_run_here();
    r->floor = e.floor;
    r->shut = e.shut;
}

int64_t zx_ctx_hold(void) {
    zx_entry e = zx_ctx_enter();
    return (int64_t)((uintptr_t)(void *)e.floor | (e.shut ? 1U : 0U));
}

void zx_ctx_free(int64_t was) {
    uintptr_t w = (uintptr_t)was;
    zx_ctx_leave((zx_entry){(zx_scope *)(w & ~(uintptr_t)1), (w & 1) != 0});
}

/* `fresh`: a panic in `f` is a separate one, even if another is going on here, because
 * somebody handles it. Otherwise it is a second one, as it would be without the boundary. */
__attribute__((noinline)) static bool catch_in(void (*f)(void *), void *arg, bool fresh) {
    zx_run *volatile r = zx_run_here();
    boundary b;
    b.frame = (uintptr_t)__builtin_frame_address(0);
    b.outer = r->boundary;
    zx_scope *volatile scope = r->scope, *volatile floor = r->floor;
    volatile bool shut = r->shut, panicking = r->panicking, apart = r->apart;
    volatile bool ok = false;
#if defined(_WIN32)
    /* It comes back with whatever is in `rax`. Never left with `longjmp`: no frame is needed. */
    b.hit = false;
    if (_setjmp(b.jump, NULL) == 0 && !b.hit) {
#else
    if (_setjmp(b.jump) == 0) {
#endif
        r->boundary = &b;
        r->apart = false;
        r->panicking = panicking && !fresh;
        f(arg);
        ok = true;
    }
    r->boundary = b.outer;
    r->apart = apart;
    r->panicking = panicking;
    r->scope = scope;
    r->floor = floor;
    r->shut = shut;
    return ok;
}

bool zx_catch_in(void (*f)(void *), void *arg) { return catch_in(f, arg, true); }

bool zx_pass_in(void (*f)(void *), void *arg) { return catch_in(f, arg, false); }

typedef struct {
    int32_t (*f)(void);
    int32_t *code;
} run_call;

static void run_it(void *arg) {
    run_call *r = arg;
    *r->code = r->f();
}

static bool zx_try(int32_t (*f)(void), int32_t *code) {
    run_call r = {f, code};
    return zx_catch_in(run_it, &r);
}

/* For a panic on a thread that C created, where no boundary has one for it. Not on the stack:
 * the frame `unwind` has there is gone once the first frame above has been cleaned up. */
static _Thread_local struct _Unwind_Exception of_no_boundary;

ZX_NORETURN static void die(const char *why);

#if defined(_WIN32)
/* libgcc's own code for an exception in the phase that runs the cleanups. `_Unwind_ForcedUnwind`
 * doesn't get past the first frame with one there (gcc 15), so we tell Windows ourselves where to
 * go. After each cleanup `_Unwind_Resume` goes on from the words in `e`. */
#define GCC_THROW 0x20474343u

/* The first frame of this stack, or of this thread. */
static uintptr_t first_frame(void) {
    CONTEXT at;
    RtlCaptureContext(&at);
    uintptr_t top = (uintptr_t)__readgsqword(8), frame = 0;
    while (at.Rip != 0 && at.Rsp < top) {
        DWORD64 base, here;
        void *data;
        RUNTIME_FUNCTION *f = RtlLookupFunctionEntry(at.Rip, &base, NULL);
        if (f == NULL) {
            break;
        }
        RtlVirtualUnwind(UNW_FLAG_NHANDLER, base, at.Rip, f, &at, &data, &here, NULL);
        frame = here;
    }
    return frame;
}

__attribute__((used)) ZX_NORETURN static void no_boundary(void) {
    if (zx_run_here()->boundary == NULL) {
        die("panic");
    }
    zx_left_to_c(&(bool){true});
    die("panic");
}

/* In place of the first frame, whose stack pointer isn't aligned for a function that starts. */
__attribute__((naked)) static void at_first_frame(void) {
    __asm__("andq $-16, %rsp\n\tsubq $32, %rsp\n\tcall no_boundary\n\tud2");
}

/* Runs the cleanups up to the boundary and continues there. Without one on this stack, all of
 * them; `zx_left_to_c` comes first then, unless C created the thread and calls nobody's code. */
static void unwind_to(struct _Unwind_Exception *e, boundary *b) {
    uintptr_t frame, to;
    if (b != NULL) {
        const _JUMP_BUFFER *j = (const _JUMP_BUFFER *)(const void *)&b->jump;
        CONTEXT at = {.Rip = j->Rip, .Rsp = j->Rsp, .Rbp = j->Rbp, .Rbx = j->Rbx,
                      .Rsi = j->Rsi, .Rdi = j->Rdi, .R12 = j->R12, .R13 = j->R13,
                      .R14 = j->R14, .R15 = j->R15};
        DWORD64 base, here;
        void *data;
        RUNTIME_FUNCTION *f = RtlLookupFunctionEntry(j->Rip, &base, NULL);
        RtlVirtualUnwind(UNW_FLAG_NHANDLER, base, j->Rip, f, &at, &data, &here, NULL);
        frame = here;
        to = j->Rip;
        b->hit = true;
    } else {
        frame = first_frame();
        to = (uintptr_t)at_first_frame;
    }
    e->private_[1] = frame;
    e->private_[2] = to;
    EXCEPTION_RECORD r = {.ExceptionCode = GCC_THROW,
                          .ExceptionFlags = EXCEPTION_NONCONTINUABLE,
                          .NumberParameters = 4,
                          .ExceptionInformation = {(ULONG_PTR)e, frame, to, 0}};
    UNWIND_HISTORY_TABLE seen = {0};
    CONTEXT c;
    RtlCaptureContext(&c);
    RtlUnwindEx((void *)frame, (void *)to, &r, e, &c, &seen);
}
#else
static _Unwind_Reason_Code unwind_stop(int version, _Unwind_Action actions,
                                       _Unwind_Exception_Class class,
                                       struct _Unwind_Exception *e,
                                       struct _Unwind_Context *cx, void *arg) {
    (void)version;
    (void)class;
    (void)e;
    (void)arg;
    /* The stack grows down: the first frame above the boundary is the one that called
     * `zx_catch_in`, which has nothing to clean up. The name of `zx_catch_in` wouldn't
     * do, since the C compiler may make copies of it. On a stack other than the
     * boundary's the addresses say nothing, and a thread that C created has none:
     * there `zx_left_to_c` comes first. */
    zx_run *r = zx_run_here();
    boundary *b = r->boundary;
    if (r->apart || b == NULL) {
        if ((actions & _UA_END_OF_STACK) != 0) {
            if (b == NULL) {
                die("panic");
            }
            zx_left_to_c(&(bool){true});
        }
        return _URC_NO_REASON;
    }
    if ((actions & _UA_END_OF_STACK) != 0 || _Unwind_GetCFA(cx) > b->frame) {
        _longjmp(b->jump, 1);
    }
    return _URC_NO_REASON;
}
#endif

/* The running test, and what went wrong in it: a panic isn't shown when it happens but
 * with the test's result. `test_lock` guards all of these. The main thread holds it
 * while it starts a test and while it writes a result, and whoever ends the program
 * takes it first: so a test has one result, no matter who ends the program and when.
 * Nothing else is taken while holding it, except the locks of stdout and of `malloc`. */
static const zx_test *cur_test;
/* Main thread only: `test.failed` comes from the function around a test. All others
 * keep their message (`msg`), including a thread that C created, where there may be
 * a boundary too (`time.timeout`), but one that only passes a panic on. */
static char *test_msg;
static size_t test_msg_len;
static const char *test_loc;
/* What is running where the program is being ended. */
static const zx_run *test_ends;
static pthread_mutex_t test_lock = PTHREAD_MUTEX_INITIALIZER;
static int test_file = -1;
/* `zex test` runs this program, and what its main thread runs. Written
 * before there is another thread. */
static bool test_program;
static const zx_run *test_main;

/* Whether a test is running: only for callers that don't need it to still be running afterwards. */
static const zx_test *test_now(void) { return __atomic_load_n(&cur_test, __ATOMIC_ACQUIRE); }

/* `loc` NULL: the location of the test. */
static void test_failed(zx_str msg, const char *loc) {
    size_t n = msg.len > 0 ? (size_t)msg.len : 0;
    char *m = malloc(n + 1);
    if (m == NULL) {
        n = 0;
    } else {
        memcpy(m, n > 0 ? (const char *)msg.ptr : "", n);
    }
    pthread_mutex_lock(&test_lock);
    char *was = test_msg;
    test_msg = m;
    test_msg_len = n;
    test_loc = loc;
    pthread_mutex_unlock(&test_lock);
    free(was);
}

void zx_test_failed(zx_str msg) { test_failed(msg, NULL); }

static void write_all(int fd, const char *s, size_t n) {
    while (n > 0) {
        ssize_t k = write(fd, s, n);
        if (k <= 0) {
            return;
        }
        s += k;
        n -= (size_t)k;
    }
}

static void test_says(const char *s) {
    write_all(test_file, s, strlen(s));
}

#if defined(_WIN32)
struct iovec {
    void *iov_base;
    size_t iov_len;
};

/* In one piece if it is short: others write there too. */
static ssize_t writev(int fd, const struct iovec *v, int n) {
    char all[2048];
    size_t len = 0;
    for (int i = 0; i < n; i += 1) {
        size_t k = v[i].iov_len;
        k = k < sizeof all - len ? k : sizeof all - len;
        memcpy(all + len, v[i].iov_base, k);
        len += k;
    }
    return len == 0 ? 0 : write(fd, all, len);
}
#endif

/* All in one `write`, if the system does so: a stop in between leaves half of it. */
static void write_parts(int fd, struct iovec *v, int n) {
    ssize_t k = writev(fd, v, n);
    for (; k >= 0 && n > 0; v += 1, n -= 1) {
        size_t did = (size_t)k < v->iov_len ? (size_t)k : v->iov_len;
        k -= (ssize_t)did;
        if (did < v->iov_len) {
            write_all(fd, (const char *)v->iov_base + did, v->iov_len - did);
        }
    }
}

static struct iovec part(const char *s, size_t n) {
    return (struct iovec){.iov_base = (void *)(uintptr_t)s, .iov_len = n};
}

static int64_t steady_ms(void) {
#if defined(_WIN32)
    return zx_w_steady() / 1000000;
#else
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (int64_t)t.tv_sec * 1000 + t.tv_nsec / 1000000;
#endif
}

/* On the way out of a test program nobody waits for a lock without a limit: its holder may be
 * waiting for this thread, since C may hold the lock of stdout while it calls the program. After
 * the first wait in vain each lock is only tried once, until the main thread continues. */
static bool ends_late;

/* `until`: 0 at first. */
static bool may_wait(int64_t *until, int ms) {
    int64_t now = steady_ms();
    if (*until == 0) {
        *until = now + ms;
    }
    if (now >= *until || __atomic_load_n(&ends_late, __ATOMIC_RELAXED)) {
        return false;
    }
    nanosleep(&(struct timespec){.tv_nsec = 1000000}, NULL);
    return true;
}

static bool in_vain(void) {
    __atomic_store_n(&ends_late, true, __ATOMIC_RELAXED);
    return false;
}

enum { WAIT_MS = 2000 };

/* Only in a test program: elsewhere the holder of the lock may be writing for a slow
 * reader, and what was printed has to come out. */
static bool take_file(FILE *f) {
    if (!test_program) {
        flockfile(f);
        return true;
    }
    for (int64_t until = 0; ftrylockfile(f) != 0;) {
        if (!may_wait(&until, WAIT_MS)) {
            return in_vain();
        }
    }
    return true;
}

static void flush_file(FILE *f) {
    if (take_file(f)) {
        fflush(f);
        funlockfile(f);
    }
}

/* `msg`, and where it happened, on stderr, on the way out. */
static void say(const char *head, const char *msg, size_t len, const char *loc) {
    bool at = loc != NULL && loc[0] != '\0';
    struct iovec v[] = {part(head, strlen(head)), part(msg, len), part("\n  at ", at ? 6 : 0),
                        part(loc, at ? strlen(loc) : 0), part("\n", 1)};
    bool mine = take_file(stderr);
    if (mine) {
        fflush(stderr);
    }
    write_parts(STDERR_FILENO, v, 5);
    if (mine) {
        funlockfile(stderr);
    }
}

/* The end that isn't a panic, with `code` or the one for a pipe that nobody reads. No time limit,
 * as with `exit` in C, since what was printed has to come out. Not so in a test program. */
int32_t zx_out_end(int32_t code) {
    if (test_program) {
        flush_file(stdout);
        flush_file(stderr);
        end_streams();
        return code;
    }
    if (fflush(stdout) != 0 && pipe_gone() && code == 0) {
        code = PIPE_GONE;
    }
    fflush(stderr);
    end_streams();
    return code;
}

/* `wait` is false in a signal handler: this thread may hold the lock itself. */
static bool take_test(bool wait) {
    for (int64_t until = 0; pthread_mutex_trylock(&test_lock) != 0;) {
        if (!may_wait(&until, WAIT_MS)) {
            return wait ? in_vain() : false;
        }
    }
    return true;
}

/* For the main thread, around what it writes about a test. Once somebody is ending
 * the program it writes nothing more and waits for the end. */
static void test_goes_on(void) {
    pthread_mutex_lock(&test_lock);
    if (test_ends != NULL) {
        pthread_mutex_unlock(&test_lock);
        for (;;) {
#if defined(_WIN32)
            Sleep(INFINITE);
#else
            pause();
#endif
        }
    }
    __atomic_store_n(&ends_late, false, __ATOMIC_RELAXED);
}

/* Releases `test_lock`: `r` ends the program, or waits while another one does, since
 * the exit code has to be that of whoever was heard. Not without a limit, as the
 * other may need the lock of stdout that this thread holds. */
static void test_ends_by(const zx_run *r) {
    if (test_ends == NULL) {
        test_ends = r;
    }
    bool other = test_ends != r;
    pthread_mutex_unlock(&test_lock);
    int64_t until = 0;
    while (other && may_wait(&until, WAIT_MS)) {
    }
}

/* In the log: the test `t` ends the program, and why. `test_lock` is held. */
static void write_stop(const zx_test *t, const char *loc, const char *why, size_t len) {
    loc = loc != NULL && loc[0] != '\0' ? loc : t->loc;
    struct iovec v[] = {part("stop ", 5), part(loc, strlen(loc)), part("\n", 1), part(why, len)};
    write_parts(test_file, v, 4);
}

/* Whoever runs `r` ends the program: with the message of `r`'s panic, else with `why`. `zex test`
 * continues with the next test in a new process. Only the first to get here is heard. Returns
 * whether a test is running, whose result reports it; if not, nobody has reported it yet. */
static bool test_stops(const char *why, const zx_run *r, bool wait) {
    if (!test_program) {
        return false;
    }
    if (!take_test(wait)) {
        return false;
    }
    const zx_test *t = cur_test;
    if (t != NULL && test_ends == NULL) {
        const char *loc = NULL;
        size_t len = strlen(why);
        if (!r->quiet && r->msg != NULL) {
            why = r->msg;
            len = (size_t)r->msg_len;
            loc = r->loc;
        } else if (r == test_main && test_msg != NULL) {
            why = test_msg;
            len = test_msg_len;
            loc = test_loc;
        }
        write_stop(t, loc, why, len);
    }
    test_ends_by(r);
    return t != NULL;
}

/* The program ends with `code`, because somebody wants it to. That goes into the log: somebody else
 * who is ending the program meanwhile may reach `_exit` first, as this one may wait for stdout. */
void zx_test_quits(int32_t code) {
    if (test_program && take_test(true)) {
        if (cur_test != NULL && test_ends == NULL) {
            char why[64];
            int n = snprintf(why, sizeof why, "the test ended the program (exit status: %d)",
                             (int)(code & 255));
            write_stop(cur_test, NULL, why, (size_t)n);
        }
        test_ends_by(zx_run_here());
    }
}

/* The program ends because of `why`, while a panic was kept here for a waiter, for a
 * caller of `zx_catch` or for the test's report: they won't hear of it. */
static void tell_kept(zx_run *r, const char *why) {
    if (!test_stops(why, r, true) && r->msg != NULL) {
        say("panic: ", r->msg, (size_t)r->msg_len, r->loc);
        r->msg = NULL;
    }
}

/* What `zx_at_exit` calls waits for no lock: this thread may hold it, or its holder may be
 * waiting for this thread. In a test program nothing here waits for one without a limit. */
ZX_NORETURN static void die(const char *why) {
    if (test_program) {
        tell_kept(zx_run_here(), why);
    }
    zx_call_at_exit();
    flush_file(stdout);
    flush_file(stderr);
    end_streams();
    _exit(101);
}

static void call_fn(void *arg) {
    const zx_fn *f = arg;
    ((void (*)(void *))f->code)(f->env);
}

bool zx_catch(const zx_fn *f) {
    zx_run *r = zx_run_here();
    /* What is going on here meanwhile, if this is part of a cleanup. */
    char *msg = r->msg;
    int64_t len = r->msg_len;
    const char *loc = r->loc;
    void *was = r->leaving;
    r->msg = NULL;
    r->leaving = NULL;
    r->catching += 1;
    bool ok = zx_catch_in(call_fn, (void *)f);
    r->catching -= 1;
    void *why = r->leaving;
    if (!ok && why == NULL) {
        /* For the caller. It stays with the run: other tasks and threads catch panics meanwhile. */
        zx_caught_free();
        r->caught = r->msg;
        r->caught_len = r->msg_len;
        r->caught_loc = r->loc;
    } else {
        free(r->msg);
    }
    r->msg = msg;
    r->msg_len = len;
    r->loc = loc;
    r->leaving = was;
    if (why != NULL) {
        /* No panic: the task has to end, or time is up. */
        r->leaving = why;
        zx_leave();
    }
    return !ok;
}

int8_t *zx_caught(int64_t *len) {
    const zx_run *r = zx_run_here();
    *len = r->caught_len;
    return (int8_t *)r->caught;
}

/* Where the panic that `zx_catch` caught happened, or "". */
int8_t *zx_caught_at(int64_t *len) {
    const zx_run *r = zx_run_here();
    const char *at = r->caught_loc != NULL ? r->caught_loc : "";
    *len = (int64_t)strlen(at);
    return (int8_t *)at;
}

void zx_caught_free(void) {
    zx_run *r = zx_run_here();
    free(r->caught);
    r->caught = NULL;
    r->caught_len = 0;
    r->caught_loc = NULL;
}

/* Runs when a function that C called is left. */
void zx_left_to_c(bool *inside) {
    if (*inside) {
        static const char why[] = "a panic cannot pass through C";
        zx_run *r = zx_run_here();
        if (r->leaving == NULL) {
            flush_file(stdout);
            tell_kept(r, why);
        }
        say("abort: ", why, sizeof why - 1, NULL);
        die(why);
    }
}

ZX_NORETURN static void unwind(void) {
#ifdef ZX_ABORT
    /* `panic = "abort"` in `zex.toml`. */
    die("panic");
#endif
    zx_run *r = zx_run_here();
    struct _Unwind_Exception *e = r->boundary != NULL ? &r->boundary->unwind : &of_no_boundary;
    r->panicking = true;
    r->floor = r->scope;
    r->shut = true;
    memset(e, 0, sizeof *e);
#if defined(_WIN32)
    unwind_to(e, r->apart ? NULL : r->boundary);
#else
    _Unwind_ForcedUnwind(e, unwind_stop, NULL);
#endif
    static const char why[] = "the stack cannot be unwound";
    say("internal error: ", why, sizeof why - 1, NULL);
    die("panic");
}

void zx_leave(void) {
    unwind();
}

/* Takes over `msg`. */
void zx_panic(zx_str msg, const char *loc) {
    zx_run *r = zx_run_here();
    bool panicking = r->panicking;
    r->leaving = NULL;
    bool kept = r->quiet || r->catching > 0;
#ifdef ZX_ABORT
    /* Nothing is unwound, so `zx_catch` won't show it. */
    kept = r->quiet;
#endif
    /* A thread that C created: nobody handles it, so `die` reports it. */
    kept = kept || (test_program && r != test_main);
    if (kept && !panicking) {
        /* Whoever waits for the task or thread, or called `zx_catch`, is told. */
        free(r->msg);
        r->msg_len = msg.len > 0 ? msg.len : 0;
        r->msg = malloc((size_t)r->msg_len + 1);
        if (r->msg == NULL) {
            r->msg_len = 0;
        } else {
            memcpy(r->msg, msg.len > 0 ? (const char *)msg.ptr : "", (size_t)r->msg_len);
        }
        r->loc = loc;
        zx_str_drop(msg);
        unwind();
    }
    flush_file(stdout);
    if (test_now() != NULL && !panicking) {
        test_failed(msg, loc);
        zx_str_drop(msg);
        unwind();
    }
    static const char twice[] = "a second panic during clean-up";
    if (panicking) {
        tell_kept(r, twice);
    }
    say(panicking ? "panic while unwinding: " : "panic: ", (const char *)msg.ptr,
        msg.len > 0 ? (size_t)msg.len : 0, loc);
    if (panicking) {
        say("abort: ", twice, sizeof twice - 1, NULL);
        die(twice);
    }
    zx_str_drop(msg);
    unwind();
}

void zx_panic_at(const char *msg, const char *loc) {
    zx_panic(ZX_STR(msg, (int64_t)strlen(msg)), loc);
}

void zx_panic_overflow(const char *loc) {
    zx_panic_at("integer overflow", loc);
}

void zx_panic_cell(bool edit, int32_t lent, const char *loc) {
    char b[96];
    snprintf(b, sizeof b, "Cell already borrowed: `%s()` while %s is in progress",
             edit ? "edit" : "read", lent < 0 ? "an `edit()`" : "a `read()`");
    zx_panic_at(b, loc);
}

/* Two borrows in a call that may not overlap do: the compiler's ownership check missed
 * it, or `unsafe` code broke its side (spec §22.1). */
void zx_panic_overlap(const char *fn, const char *loc) {
    char b[512];
    snprintf(b, sizeof b, "restrict: two parameters overlap in `%s`", fn);
    zx_panic_at(b, loc);
}

void zx_panic_index(int64_t i, int64_t len, const char *loc) {
    char b[96];
    snprintf(b, sizeof b, "index out of range: index %lld, length %lld", (long long)i,
             (long long)len);
    zx_panic_at(b, loc);
}

void zx_panic_index_u64(int64_t i, int64_t len, const char *loc) {
    char b[96];
    snprintf(b, sizeof b, "index out of range: index %llu, length %lld",
             (unsigned long long)i, (long long)len);
    zx_panic_at(b, loc);
}

void zx_panic_slice(int64_t lo, int64_t hi, int64_t len, const char *loc) {
    char b[128];
    snprintf(b, sizeof b, "slice out of range: start %lld, end %lld, length %lld",
             (long long)lo, (long long)hi, (long long)len);
    zx_panic_at(b, loc);
}

void zx_unreachable(void) {
    zx_fatal("internal error: the program came to a place that cannot be reached; please "
             "report this error of the compiler");
}

uint8_t *zx_view_moved(void *data, uint8_t *to) {
    (void)data;
    (void)to;
    zx_fatal("internal error: an interface value that borrows a view was moved to other "
             "memory; please report this error of the compiler");
}

/* ----------------------------------------------------- stack overflow */

/* How far below the last page of the stack one access can go. `zex build`
 * makes the C compiler touch every page of a frame larger than a page, in
 * order from the top: gcc on arm64 every 64 KiB, the others every 4 KiB. A
 * smaller frame isn't probed and reaches at most that far. The guard below the
 * main stack is larger (1 MiB on Linux, 56 MiB on macOS), so the first touch
 * beyond the stack faults in the guard. */
#define PROBE_REACH ((uintptr_t)68 << 10)

#if !defined(_WIN32)
/* Where the stack pointer was at the fault. */
static uintptr_t fault_sp(void *cx) {
    ucontext_t *u = cx;
#if defined(__APPLE__) && defined(__aarch64__)
    return (uintptr_t)u->uc_mcontext->__ss.__sp;
#elif defined(__APPLE__) && defined(__x86_64__)
    return (uintptr_t)u->uc_mcontext->__ss.__rsp;
#elif defined(__linux__) && defined(__aarch64__)
    return (uintptr_t)u->uc_mcontext.sp;
#elif defined(__linux__) && defined(__x86_64__)
    return (uintptr_t)u->uc_mcontext.gregs[REG_RSP];
#else
    (void)u;
    return UINTPTR_MAX;
#endif
}
#endif

#if defined(__APPLE__)
/* The system's `___chkstk_darwin` touches the pages of a frame before the stack
 * pointer moves, so its fault may be far below the stack pointer, near the limit. Its
 * code is 108 bytes on arm64 and 104 on x86_64 (macOS 15, measured with `dladdr`); a
 * fault with the pc in the first CHKSTK_SIZE bytes counts as one of its own. */
extern char __chkstk_darwin[];
#define CHKSTK_SIZE ((uintptr_t)128)

/* Where the code was at the fault. */
static uintptr_t fault_pc(void *cx) {
    ucontext_t *u = cx;
#if defined(__aarch64__)
    return (uintptr_t)u->uc_mcontext->__ss.__pc;
#elif defined(__x86_64__)
    return (uintptr_t)u->uc_mcontext->__ss.__rip;
#else
    (void)u;
    return 0;
#endif
}
#endif

/* Whether a fault at `at` is the stack running out. It is if `at` is
 * below the top of the stack and no further down than one probe reaches
 * beyond the frame being created: below the stack pointer (a frame that
 * already exists, or a call), or, on macOS only and from inside
 * `___chkstk_darwin`, below the limit of the stack. A fault anywhere
 * else, such as from an `unsafe` pointer to null, to the heap, or
 * further into the guard, isn't called a stack overflow. The top and the
 * limit are those of the running context: every stack has a guard of at
 * least PROBE_REACH below it. */
static bool stack_ran_out(uintptr_t at, uintptr_t sp, uintptr_t pc) {
    const zx_run *r = (const zx_run *)zx_here;
    if (r == NULL) {
        return false;
    }
    uintptr_t stack_top = r->stack_top;
    if (at >= stack_top) {
        return false;
    }
    bool near_sp = sp != UINTPTR_MAX && sp < stack_top && at + PROBE_REACH >= sp;
#if defined(__APPLE__)
    bool in_chkstk = pc - (uintptr_t)__chkstk_darwin < CHKSTK_SIZE;
    bool near_low = in_chkstk && r->stack_low != 0 && at + PROBE_REACH >= r->stack_low;
    return near_sp || near_low;
#else
    (void)pc;
    return near_sp;
#endif
}

#if defined(_WIN32)
/* The stack ran into its guard: there is no room to clean up. Windows leaves this much for
 * whoever hears of it (`zx_watch_thread`). */
#define FOR_FAULT (64u << 10)

/* Before all other handlers. Most of what comes by is an exception that somebody handles. */
static LONG CALLBACK on_fault(EXCEPTION_POINTERS *p) {
    const EXCEPTION_RECORD *e = p->ExceptionRecord;
    bool out = e->ExceptionCode == EXCEPTION_STACK_OVERFLOW;
    if (e->ExceptionCode == EXCEPTION_ACCESS_VIOLATION && e->NumberParameters >= 2) {
        out = stack_ran_out(e->ExceptionInformation[1], p->ContextRecord->Rsp, 0);
    }
    if (!out) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    /* None on a C thread that never came here. */
    static const zx_run none;
    const zx_run *r = zx_here != NULL ? (const zx_run *)zx_here : &none;
    bool told = test_stops("stack overflow", r, false);
    if (ftrylockfile(stdout) == 0) {
        fflush(stdout);
    }
    char b[96] = "panic: stack overflow\n";
    if (r->task != NULL) {
        snprintf(b, sizeof b, "panic: stack overflow in task %lld; raise [runtime] stack\n",
                 (long long)r->id);
    }
    if (!told) {
        write_all(2, b, strlen(b));
    }
    end_streams();
    _exit(101);
}

/* Nobody handles the exception, and the program ends with its code. */
static LONG CALLBACK on_end(EXCEPTION_POINTERS *p) {
    (void)p;
    if (test_program && take_test(false)) {
        static const zx_run none;
        test_ends_by(zx_here != NULL ? (const zx_run *)zx_here : &none);
    }
    end_streams();
    return EXCEPTION_CONTINUE_SEARCH;
}

void *zx_watch_thread(void) {
    static char yes;
    ULONG room = FOR_FAULT;
    return SetThreadStackGuarantee(&room) ? &yes : NULL;
}

void zx_unwatch_thread(void *alt) { (void)alt; }
#else
/* The stack ran into its guard: there is no room to clean up. */
static void on_fault(int sig, siginfo_t *info, void *cx) {
#if defined(__APPLE__)
    uintptr_t pc = fault_pc(cx);
#else
    uintptr_t pc = 0;
#endif
    if (stack_ran_out((uintptr_t)info->si_addr, fault_sp(cx), pc)) {
        static const char msg[] = "panic: stack overflow\n";
        const zx_run *r = (const zx_run *)zx_here;
        bool told = test_stops("stack overflow", r, false);
        if (ftrylockfile(stdout) == 0) {
            fflush(stdout);
        }
        if (!told && r->task == NULL) {
            write_all(2, msg, sizeof msg - 1);
        } else if (!told) {
            char b[96];
            int n = snprintf(b, sizeof b,
                             "panic: stack overflow in task %lld; raise [runtime] stack\n",
                             (long long)r->id);
            write_all(2, b, (size_t)n);
        }
        _exit(101);
    }
    if (test_program && take_test(false)) {
        /* None on a C thread that never came here. */
        static const zx_run none;
        test_ends_by(zx_here != NULL ? (const zx_run *)zx_here : &none);
    }
    signal(sig, SIG_DFL);
    raise(sig);
}

void *zx_watch_thread(void) {
    size_t alt = 1u << 16;
    void *mem = mmap(NULL, alt, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    if (mem == MAP_FAILED) {
        return NULL;
    }
    stack_t st = {.ss_sp = mem, .ss_size = alt, .ss_flags = 0};
    if (sigaltstack(&st, NULL) != 0) {
        munmap(mem, alt);
        return NULL;
    }
    return mem;
}

void zx_unwatch_thread(void *alt) {
    if (alt != NULL) {
        stack_t st = {.ss_flags = SS_DISABLE, .ss_size = 1u << 16};
        sigaltstack(&st, NULL);
        munmap(alt, 1u << 16);
    }
}
#endif

void zx_fatal(const char *why) {
    bool told = test_stops(why, zx_run_here(), true);
    flush_file(stdout);
    if (!told) {
        say("panic: ", why, strlen(why), NULL);
    }
    die(why);
}

static void watch_stack(void) {
    zx_run *r = zx_run_here();
#if defined(_WIN32)
    /* The block of the thread says where its stack is: the top, and where its memory begins. */
    r->stack_top = (uintptr_t)__readgsqword(0x08);
    r->stack_low = (uintptr_t)__readgsqword(0x1478);
    zx_watch_thread();
    AddVectoredExceptionHandler(1, on_fault);
    SetUnhandledExceptionFilter(on_end);
}
#else
#if defined(__APPLE__)
    /* The system says where the main stack is. */
    pthread_t self = pthread_self();
    r->stack_top = (uintptr_t)pthread_get_stackaddr_np(self);
    r->stack_low = r->stack_top - (uintptr_t)pthread_get_stacksize_np(self);
#else
    /* Not the address of a variable: ASan may keep those elsewhere. The stack may grow to
     * its limit below the top of the stack, which is a little above this frame, so the
     * limit computed here is a little too low. That only widens the guard by what lies
     * above (the arguments and the environment). */
    uintptr_t here = (uintptr_t)__builtin_frame_address(0);
    struct rlimit lim;
    r->stack_top = here + (1u << 16);
    r->stack_low = 0;
    if (getrlimit(RLIMIT_STACK, &lim) == 0 && lim.rlim_cur != RLIM_INFINITY &&
        here > (uintptr_t)lim.rlim_cur) {
        r->stack_low = here - (uintptr_t)lim.rlim_cur;
    }
#endif
    if (zx_watch_thread() == NULL) {
        return;
    }
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = on_fault;
    sa.sa_flags = SA_SIGINFO | SA_ONSTACK;
    sigemptyset(&sa.sa_mask);
    sigaction(SIGSEGV, &sa, NULL);
    sigaction(SIGBUS, &sa, NULL);
}
#endif

/* ------------------------------------------------------------- memory */

void *zx_alloc(size_t size) {
    void *p = malloc(size > 0 ? size : 1);
    if (ZX_UNLIKELY(p == NULL)) {
        static const char why[] = "out of memory";
        flush_file(stdout);
        say("panic: ", why, sizeof why - 1, NULL);
        die(why);
    }
    return p;
}

/* A program may ask for more than there can be, and gets null.
 * ASan would end it there. */
#if defined(__has_feature)
#if __has_feature(address_sanitizer) && !defined(__SANITIZE_ADDRESS__)
#define __SANITIZE_ADDRESS__ 1
#endif
#endif
#if defined(__SANITIZE_ADDRESS__)
const char *__asan_default_options(void);
const char *__asan_default_options(void) {
    return "allocator_may_return_null=1";
}
#endif

/* Reports about memory, from any task or thread. `report_lock` guards all of these
 * and is held from the first line of a report to its last (`zx_report_turn`). */
static pthread_mutex_t report_lock = PTHREAD_MUTEX_INITIALIZER;
/* What makes a test fail although it did everything it should. */
static FILE *notes;
static char *notes_text;
static size_t notes_len;
static bool kept_allowed;
/* From the start of a test until its notes are taken. */
static bool takes_notes;
/* Where a report goes. */
static FILE *told;

/* Around the calls for one report. Without tasks and threads nobody needs it, and then
 * nothing calls it; two threads created by C that report at the same time do race then.
 * It would stay locked if somebody left in between, but nobody does: `tell` and
 * `kept_by` of alloc.block only call the functions here that write a report, which don't
 * allocate from Zex's allocators and don't run any code of the program, so nothing in
 * there suspends, is cancelled or gets back to a report. The overflow checks in a debug
 * build can't fail: they count blocks that are in memory, and add up their sizes. */
void zx_report_turn(bool on) {
    if (on) {
        pthread_mutex_lock(&report_lock);
    } else {
        pthread_mutex_unlock(&report_lock);
    }
}

void zx_report(int8_t *what, int64_t blocks, bool fails) {
    const char *head = "warning: ";
    told = stderr;
    if (fails && takes_notes) {
        if (notes == NULL) {
#if defined(_WIN32)
            notes = zx_w_notes();
#else
            notes = open_memstream(&notes_text, &notes_len);
#endif
        } else {
            fputc('\n', notes);
        }
        if (notes != NULL) {
            told = notes;
            head = "";
        }
    }
    fflush(stdout);
    fprintf(told, "%s%s: %lld block%s", head, (const char *)what, (long long)blocks,
            blocks == 1 ? "" : "s");
    if (told == stderr) {
        fputc('\n', told);
    }
}

/* Another line of the current report. */
static void report_line(void) {
    fputs(told == stderr ? "  " : "\n        ", told);
}

void zx_report_help(int8_t *help) {
    report_line();
    fprintf(told, "= help: %s%s", (const char *)help, told == stderr ? "\n" : "");
}

void zx_report_place(int64_t blocks, int64_t bytes, int8_t *at) {
    const char *where = at != NULL ? (const char *)at : "the start of the program";
    report_line();
    if (blocks == 0) {
        fprintf(told, "and others, such as at %s", where);
    } else {
        fprintf(told, "%lld block%s, %lld bytes, made at %s", (long long)blocks,
                blocks == 1 ? "" : "s", (long long)bytes, where);
    }
    if (told == stderr) {
        fputc('\n', told);
    }
}

bool zx_same_text(int8_t *a, int8_t *b) {
    return a == b || (a != NULL && b != NULL && strcmp((char *)a, (char *)b) == 0);
}

void zx_allow_kept(void) {
    pthread_mutex_lock(&report_lock);
    kept_allowed = true;
    pthread_mutex_unlock(&report_lock);
}

/* Places that kept a region, so that each is reported once. */
static int8_t *kept_at[64];
static size_t kept_n;

static bool new_place(int8_t *at) {
    if (kept_allowed) {
        return false;
    }
    for (size_t i = 0; i < kept_n; i += 1) {
        if (zx_same_text(kept_at[i], at)) {
            return false;
        }
    }
    if (kept_n == sizeof kept_at / sizeof *kept_at) {
        return false;
    }
    kept_at[kept_n++] = at;
    return true;
}

bool zx_kept_at(int8_t *at) {
    pthread_mutex_lock(&report_lock);
    bool is_new = new_place(at);
    pthread_mutex_unlock(&report_lock);
    return is_new;
}

void zx_still_used(int64_t blocks, int8_t *at) {
    static const char why[] = "the memory of an allocator is still in use after its `with` block";
    char b[256];
    snprintf(b, sizeof b, "abort: %s: %lld block%s%s", why, (long long)blocks,
             blocks == 1 ? "" : "s", at != NULL ? ", the last one made at " : "");
    const char *where = at != NULL ? (const char *)at : "";
    flush_file(stdout);
    say(b, where, strlen(where), NULL);
    die(why);
}

/* ----------------------------------------------------------- integers */

uint64_t zx_hash_key[3];


int64_t zx_pow_impl(zx_wide a, zx_wide n, int64_t min, uint64_t max, const char *loc) {
    if (n.neg) {
        char b[64];
        snprintf(b, sizeof b, "negative exponent: -%llu", (unsigned long long)n.mag);
        zx_panic_at(b, loc);
    }
    bool neg = a.neg && (n.mag & 1) != 0;
    uint64_t top = neg ? 0 - (uint64_t)min : max;
    uint64_t r = 1;
    if (a.mag > 1) {
        for (uint64_t i = 0; i < n.mag; i++) {
            if (__builtin_mul_overflow(r, a.mag, &r) || r > top) {
                zx_panic_at("integer overflow", loc);
            }
        }
    } else if (n.mag > 0) {
        r = a.mag;
    }
    return (int64_t)(neg ? 0 - r : r);
}

int64_t zx_range_len(zx_wide lo, zx_wide hi, bool incl, const char *loc) {
    uint64_t a = lo.neg ? 0 - lo.mag : lo.mag;
    uint64_t b = hi.neg ? 0 - hi.mag : hi.mag;
    /* For negative numbers too, the bits are in order. */
    if (lo.neg == hi.neg ? a > b : hi.neg) {
        return 0;
    }
    uint64_t n = b - a;
    if (n > (uint64_t)INT64_MAX - incl) {
        zx_panic_at("integer overflow", loc);
    }
    return (int64_t)(n + incl);
}

/* ----------------------------------------------------- text of floats */

__extension__ typedef unsigned __int128 wide;

/* 10^k for k from -342 to 324 as a 128-bit number with the highest bit set, rounded
 * up; exact from 0 to 55. The interpreter, which writes numbers the way Rust does,
 * checks what they produce (tests/run/14_float_text.zex). */
typedef struct ten {
    uint64_t hi, lo;
} ten;
#define TEN_MIN (-342)
static const ten tens[] = {
    {0xeef453d6923bd65a, 0x113faa2906a13b40}, {0x9558b4661b6565f8, 0x4ac7ca59a424c508},
    {0xbaaee17fa23ebf76, 0x5d79bcf00d2df64a}, {0xe95a99df8ace6f53, 0xf4d82c2c107973dd},
    {0x91d8a02bb6c10594, 0x79071b9b8a4be86a}, {0xb64ec836a47146f9, 0x9748e2826cdee285},
    {0xe3e27a444d8d98b7, 0xfd1b1b2308169b26}, {0x8e6d8c6ab0787f72, 0xfe30f0f5e50e20f8},
    {0xb208ef855c969f4f, 0xbdbd2d335e51a936}, {0xde8b2b66b3bc4723, 0xad2c788035e61383},
    {0x8b16fb203055ac76, 0x4c3bcb5021afcc32}, {0xaddcb9e83c6b1793, 0xdf4abe242a1bbf3e},
    {0xd953e8624b85dd78, 0xd71d6dad34a2af0e}, {0x87d4713d6f33aa6b, 0x8672648c40e5ad69},
    {0xa9c98d8ccb009506, 0x680efdaf511f18c3}, {0xd43bf0effdc0ba48, 0x0212bd1b2566def3},
    {0x84a57695fe98746d, 0x014bb630f7604b58}, {0xa5ced43b7e3e9188, 0x419ea3bd35385e2e},
    {0xcf42894a5dce35ea, 0x52064cac828675ba}, {0x818995ce7aa0e1b2, 0x7343efebd1940994},
    {0xa1ebfb4219491a1f, 0x1014ebe6c5f90bf9}, {0xca66fa129f9b60a6, 0xd41a26e077774ef7},
    {0xfd00b897478238d0, 0x8920b098955522b5}, {0x9e20735e8cb16382, 0x55b46e5f5d5535b1},
    {0xc5a890362fddbc62, 0xeb2189f734aa831e}, {0xf712b443bbd52b7b, 0xa5e9ec7501d523e5},
    {0x9a6bb0aa55653b2d, 0x47b233c92125366f}, {0xc1069cd4eabe89f8, 0x999ec0bb696e840b},
    {0xf148440a256e2c76, 0xc00670ea43ca250e}, {0x96cd2a865764dbca, 0x380406926a5e5729},
    {0xbc807527ed3e12bc, 0xc605083704f5ecf3}, {0xeba09271e88d976b, 0xf7864a44c633682f},
    {0x93445b8731587ea3, 0x7ab3ee6afbe0211e}, {0xb8157268fdae9e4c, 0x5960ea05bad82965},
    {0xe61acf033d1a45df, 0x6fb92487298e33be}, {0x8fd0c16206306bab, 0xa5d3b6d479f8e057},
    {0xb3c4f1ba87bc8696, 0x8f48a4899877186d}, {0xe0b62e2929aba83c, 0x331acdabfe94de88},
    {0x8c71dcd9ba0b4925, 0x9ff0c08b7f1d0b15}, {0xaf8e5410288e1b6f, 0x07ecf0ae5ee44dda},
    {0xdb71e91432b1a24a, 0xc9e82cd9f69d6151}, {0x892731ac9faf056e, 0xbe311c083a225cd3},
    {0xab70fe17c79ac6ca, 0x6dbd630a48aaf407}, {0xd64d3d9db981787d, 0x092cbbccdad5b109},
    {0x85f0468293f0eb4e, 0x25bbf56008c58ea6}, {0xa76c582338ed2621, 0xaf2af2b80af6f24f},
    {0xd1476e2c07286faa, 0x1af5af660db4aee2}, {0x82cca4db847945ca, 0x50d98d9fc890ed4e},
    {0xa37fce126597973c, 0xe50ff107bab528a1}, {0xcc5fc196fefd7d0c, 0x1e53ed49a96272c9},
    {0xff77b1fcbebcdc4f, 0x25e8e89c13bb0f7b}, {0x9faacf3df73609b1, 0x77b191618c54e9ad},
    {0xc795830d75038c1d, 0xd59df5b9ef6a2418}, {0xf97ae3d0d2446f25, 0x4b0573286b44ad1e},
    {0x9becce62836ac577, 0x4ee367f9430aec33}, {0xc2e801fb244576d5, 0x229c41f793cda740},
    {0xf3a20279ed56d48a, 0x6b43527578c11110}, {0x9845418c345644d6, 0x830a13896b78aaaa},
    {0xbe5691ef416bd60c, 0x23cc986bc656d554}, {0xedec366b11c6cb8f, 0x2cbfbe86b7ec8aa9},
    {0x94b3a202eb1c3f39, 0x7bf7d71432f3d6aa}, {0xb9e08a83a5e34f07, 0xdaf5ccd93fb0cc54},
    {0xe858ad248f5c22c9, 0xd1b3400f8f9cff69}, {0x91376c36d99995be, 0x23100809b9c21fa2},
    {0xb58547448ffffb2d, 0xabd40a0c2832a78b}, {0xe2e69915b3fff9f9, 0x16c90c8f323f516d},
    {0x8dd01fad907ffc3b, 0xae3da7d97f6792e4}, {0xb1442798f49ffb4a, 0x99cd11cfdf41779d},
    {0xdd95317f31c7fa1d, 0x40405643d711d584}, {0x8a7d3eef7f1cfc52, 0x482835ea666b2573},
    {0xad1c8eab5ee43b66, 0xda3243650005eed0}, {0xd863b256369d4a40, 0x90bed43e40076a83},
    {0x873e4f75e2224e68, 0x5a7744a6e804a292}, {0xa90de3535aaae202, 0x711515d0a205cb37},
    {0xd3515c2831559a83, 0x0d5a5b44ca873e04}, {0x8412d9991ed58091, 0xe858790afe9486c3},
    {0xa5178fff668ae0b6, 0x626e974dbe39a873}, {0xce5d73ff402d98e3, 0xfb0a3d212dc81290},
    {0x80fa687f881c7f8e, 0x7ce66634bc9d0b9a}, {0xa139029f6a239f72, 0x1c1fffc1ebc44e81},
    {0xc987434744ac874e, 0xa327ffb266b56221}, {0xfbe9141915d7a922, 0x4bf1ff9f0062baa9},
    {0x9d71ac8fada6c9b5, 0x6f773fc3603db4aa}, {0xc4ce17b399107c22, 0xcb550fb4384d21d4},
    {0xf6019da07f549b2b, 0x7e2a53a146606a49}, {0x99c102844f94e0fb, 0x2eda7444cbfc426e},
    {0xc0314325637a1939, 0xfa911155fefb5309}, {0xf03d93eebc589f88, 0x793555ab7eba27cb},
    {0x96267c7535b763b5, 0x4bc1558b2f3458df}, {0xbbb01b9283253ca2, 0x9eb1aaedfb016f17},
    {0xea9c227723ee8bcb, 0x465e15a979c1cadd}, {0x92a1958a7675175f, 0x0bfacd89ec191eca},
    {0xb749faed14125d36, 0xcef980ec671f667c}, {0xe51c79a85916f484, 0x82b7e12780e7401b},
    {0x8f31cc0937ae58d2, 0xd1b2ecb8b0908811}, {0xb2fe3f0b8599ef07, 0x861fa7e6dcb4aa16},
    {0xdfbdcece67006ac9, 0x67a791e093e1d49b}, {0x8bd6a141006042bd, 0xe0c8bb2c5c6d24e1},
    {0xaecc49914078536d, 0x58fae9f773886e19}, {0xda7f5bf590966848, 0xaf39a475506a899f},
    {0x888f99797a5e012d, 0x6d8406c952429604}, {0xaab37fd7d8f58178, 0xc8e5087ba6d33b84},
    {0xd5605fcdcf32e1d6, 0xfb1e4a9a90880a65}, {0x855c3be0a17fcd26, 0x5cf2eea09a550680},
    {0xa6b34ad8c9dfc06f, 0xf42faa48c0ea481f}, {0xd0601d8efc57b08b, 0xf13b94daf124da27},
    {0x823c12795db6ce57, 0x76c53d08d6b70859}, {0xa2cb1717b52481ed, 0x54768c4b0c64ca6f},
    {0xcb7ddcdda26da268, 0xa9942f5dcf7dfd0a}, {0xfe5d54150b090b02, 0xd3f93b35435d7c4d},
    {0x9efa548d26e5a6e1, 0xc47bc5014a1a6db0}, {0xc6b8e9b0709f109a, 0x359ab6419ca1091c},
    {0xf867241c8cc6d4c0, 0xc30163d203c94b63}, {0x9b407691d7fc44f8, 0x79e0de63425dcf1e},
    {0xc21094364dfb5636, 0x985915fc12f542e5}, {0xf294b943e17a2bc4, 0x3e6f5b7b17b2939e},
    {0x979cf3ca6cec5b5a, 0xa705992ceecf9c43}, {0xbd8430bd08277231, 0x50c6ff782a838354},
    {0xece53cec4a314ebd, 0xa4f8bf5635246429}, {0x940f4613ae5ed136, 0x871b7795e136be9a},
    {0xb913179899f68584, 0x28e2557b59846e40}, {0xe757dd7ec07426e5, 0x331aeada2fe589d0},
    {0x9096ea6f3848984f, 0x3ff0d2c85def7622}, {0xb4bca50b065abe63, 0x0fed077a756b53aa},
    {0xe1ebce4dc7f16dfb, 0xd3e8495912c62895}, {0x8d3360f09cf6e4bd, 0x64712dd7abbbd95d},
    {0xb080392cc4349dec, 0xbd8d794d96aacfb4}, {0xdca04777f541c567, 0xecf0d7a0fc5583a1},
    {0x89e42caaf9491b60, 0xf41686c49db57245}, {0xac5d37d5b79b6239, 0x311c2875c522ced6},
    {0xd77485cb25823ac7, 0x7d633293366b828c}, {0x86a8d39ef77164bc, 0xae5dff9c02033198},
    {0xa8530886b54dbdeb, 0xd9f57f830283fdfd}, {0xd267caa862a12d66, 0xd072df63c324fd7c},
    {0x8380dea93da4bc60, 0x4247cb9e59f71e6e}, {0xa46116538d0deb78, 0x52d9be85f074e609},
    {0xcd795be870516656, 0x67902e276c921f8c}, {0x806bd9714632dff6, 0x00ba1cd8a3db53b7},
    {0xa086cfcd97bf97f3, 0x80e8a40eccd228a5}, {0xc8a883c0fdaf7df0, 0x6122cd128006b2ce},
    {0xfad2a4b13d1b5d6c, 0x796b805720085f82}, {0x9cc3a6eec6311a63, 0xcbe3303674053bb1},
    {0xc3f490aa77bd60fc, 0xbedbfc4411068a9d}, {0xf4f1b4d515acb93b, 0xee92fb5515482d45},
    {0x991711052d8bf3c5, 0x751bdd152d4d1c4b}, {0xbf5cd54678eef0b6, 0xd262d45a78a0635e},
    {0xef340a98172aace4, 0x86fb897116c87c35}, {0x9580869f0e7aac0e, 0xd45d35e6ae3d4da1},
    {0xbae0a846d2195712, 0x8974836059cca10a}, {0xe998d258869facd7, 0x2bd1a438703fc94c},
    {0x91ff83775423cc06, 0x7b6306a34627ddd0}, {0xb67f6455292cbf08, 0x1a3bc84c17b1d543},
    {0xe41f3d6a7377eeca, 0x20caba5f1d9e4a94}, {0x8e938662882af53e, 0x547eb47b7282ee9d},
    {0xb23867fb2a35b28d, 0xe99e619a4f23aa44}, {0xdec681f9f4c31f31, 0x6405fa00e2ec94d5},
    {0x8b3c113c38f9f37e, 0xde83bc408dd3dd05}, {0xae0b158b4738705e, 0x9624ab50b148d446},
    {0xd98ddaee19068c76, 0x3badd624dd9b0958}, {0x87f8a8d4cfa417c9, 0xe54ca5d70a80e5d7},
    {0xa9f6d30a038d1dbc, 0x5e9fcf4ccd211f4d}, {0xd47487cc8470652b, 0x7647c32000696720},
    {0x84c8d4dfd2c63f3b, 0x29ecd9f40041e074}, {0xa5fb0a17c777cf09, 0xf468107100525891},
    {0xcf79cc9db955c2cc, 0x7182148d4066eeb5}, {0x81ac1fe293d599bf, 0xc6f14cd848405531},
    {0xa21727db38cb002f, 0xb8ada00e5a506a7d}, {0xca9cf1d206fdc03b, 0xa6d90811f0e4851d},
    {0xfd442e4688bd304a, 0x908f4a166d1da664}, {0x9e4a9cec15763e2e, 0x9a598e4e043287ff},
    {0xc5dd44271ad3cdba, 0x40eff1e1853f29fe}, {0xf7549530e188c128, 0xd12bee59e68ef47d},
    {0x9a94dd3e8cf578b9, 0x82bb74f8301958cf}, {0xc13a148e3032d6e7, 0xe36a52363c1faf02},
    {0xf18899b1bc3f8ca1, 0xdc44e6c3cb279ac2}, {0x96f5600f15a7b7e5, 0x29ab103a5ef8c0ba},
    {0xbcb2b812db11a5de, 0x7415d448f6b6f0e8}, {0xebdf661791d60f56, 0x111b495b3464ad22},
    {0x936b9fcebb25c995, 0xcab10dd900beec35}, {0xb84687c269ef3bfb, 0x3d5d514f40eea743},
    {0xe65829b3046b0afa, 0x0cb4a5a3112a5113}, {0x8ff71a0fe2c2e6dc, 0x47f0e785eaba72ac},
    {0xb3f4e093db73a093, 0x59ed216765690f57}, {0xe0f218b8d25088b8, 0x306869c13ec3532d},
    {0x8c974f7383725573, 0x1e414218c73a13fc}, {0xafbd2350644eeacf, 0xe5d1929ef90898fb},
    {0xdbac6c247d62a583, 0xdf45f746b74abf3a}, {0x894bc396ce5da772, 0x6b8bba8c328eb784},
    {0xab9eb47c81f5114f, 0x066ea92f3f326565}, {0xd686619ba27255a2, 0xc80a537b0efefebe},
    {0x8613fd0145877585, 0xbd06742ce95f5f37}, {0xa798fc4196e952e7, 0x2c48113823b73705},
    {0xd17f3b51fca3a7a0, 0xf75a15862ca504c6}, {0x82ef85133de648c4, 0x9a984d73dbe722fc},
    {0xa3ab66580d5fdaf5, 0xc13e60d0d2e0ebbb}, {0xcc963fee10b7d1b3, 0x318df905079926a9},
    {0xffbbcfe994e5c61f, 0xfdf17746497f7053}, {0x9fd561f1fd0f9bd3, 0xfeb6ea8bedefa634},
    {0xc7caba6e7c5382c8, 0xfe64a52ee96b8fc1}, {0xf9bd690a1b68637b, 0x3dfdce7aa3c673b1},
    {0x9c1661a651213e2d, 0x06bea10ca65c084f}, {0xc31bfa0fe5698db8, 0x486e494fcff30a63},
    {0xf3e2f893dec3f126, 0x5a89dba3c3efccfb}, {0x986ddb5c6b3a76b7, 0xf89629465a75e01d},
    {0xbe89523386091465, 0xf6bbb397f1135824}, {0xee2ba6c0678b597f, 0x746aa07ded582e2d},
    {0x94db483840b717ef, 0xa8c2a44eb4571cdd}, {0xba121a4650e4ddeb, 0x92f34d62616ce414},
    {0xe896a0d7e51e1566, 0x77b020baf9c81d18}, {0x915e2486ef32cd60, 0x0ace1474dc1d122f},
    {0xb5b5ada8aaff80b8, 0x0d819992132456bb}, {0xe3231912d5bf60e6, 0x10e1fff697ed6c6a},
    {0x8df5efabc5979c8f, 0xca8d3ffa1ef463c2}, {0xb1736b96b6fd83b3, 0xbd308ff8a6b17cb3},
    {0xddd0467c64bce4a0, 0xac7cb3f6d05ddbdf}, {0x8aa22c0dbef60ee4, 0x6bcdf07a423aa96c},
    {0xad4ab7112eb3929d, 0x86c16c98d2c953c7}, {0xd89d64d57a607744, 0xe871c7bf077ba8b8},
    {0x87625f056c7c4a8b, 0x11471cd764ad4973}, {0xa93af6c6c79b5d2d, 0xd598e40d3dd89bd0},
    {0xd389b47879823479, 0x4aff1d108d4ec2c4}, {0x843610cb4bf160cb, 0xcedf722a585139bb},
    {0xa54394fe1eedb8fe, 0xc2974eb4ee658829}, {0xce947a3da6a9273e, 0x733d226229feea33},
    {0x811ccc668829b887, 0x0806357d5a3f5260}, {0xa163ff802a3426a8, 0xca07c2dcb0cf26f8},
    {0xc9bcff6034c13052, 0xfc89b393dd02f0b6}, {0xfc2c3f3841f17c67, 0xbbac2078d443ace3},
    {0x9d9ba7832936edc0, 0xd54b944b84aa4c0e}, {0xc5029163f384a931, 0x0a9e795e65d4df12},
    {0xf64335bcf065d37d, 0x4d4617b5ff4a16d6}, {0x99ea0196163fa42e, 0x504bced1bf8e4e46},
    {0xc06481fb9bcf8d39, 0xe45ec2862f71e1d7}, {0xf07da27a82c37088, 0x5d767327bb4e5a4d},
    {0x964e858c91ba2655, 0x3a6a07f8d510f870}, {0xbbe226efb628afea, 0x890489f70a55368c},
    {0xeadab0aba3b2dbe5, 0x2b45ac74ccea842f}, {0x92c8ae6b464fc96f, 0x3b0b8bc90012929e},
    {0xb77ada0617e3bbcb, 0x09ce6ebb40173745}, {0xe55990879ddcaabd, 0xcc420a6a101d0516},
    {0x8f57fa54c2a9eab6, 0x9fa946824a12232e}, {0xb32df8e9f3546564, 0x47939822dc96abfa},
    {0xdff9772470297ebd, 0x59787e2b93bc56f8}, {0x8bfbea76c619ef36, 0x57eb4edb3c55b65b},
    {0xaefae51477a06b03, 0xede622920b6b23f2}, {0xdab99e59958885c4, 0xe95fab368e45ecee},
    {0x88b402f7fd75539b, 0x11dbcb0218ebb415}, {0xaae103b5fcd2a881, 0xd652bdc29f26a11a},
    {0xd59944a37c0752a2, 0x4be76d3346f04960}, {0x857fcae62d8493a5, 0x6f70a4400c562ddc},
    {0xa6dfbd9fb8e5b88e, 0xcb4ccd500f6bb953}, {0xd097ad07a71f26b2, 0x7e2000a41346a7a8},
    {0x825ecc24c873782f, 0x8ed400668c0c28c9}, {0xa2f67f2dfa90563b, 0x728900802f0f32fb},
    {0xcbb41ef979346bca, 0x4f2b40a03ad2ffba}, {0xfea126b7d78186bc, 0xe2f610c84987bfa9},
    {0x9f24b832e6b0f436, 0x0dd9ca7d2df4d7ca}, {0xc6ede63fa05d3143, 0x91503d1c79720dbc},
    {0xf8a95fcf88747d94, 0x75a44c6397ce912b}, {0x9b69dbe1b548ce7c, 0xc986afbe3ee11abb},
    {0xc24452da229b021b, 0xfbe85badce996169}, {0xf2d56790ab41c2a2, 0xfae27299423fb9c4},
    {0x97c560ba6b0919a5, 0xdccd879fc967d41b}, {0xbdb6b8e905cb600f, 0x5400e987bbc1c921},
    {0xed246723473e3813, 0x290123e9aab23b69}, {0x9436c0760c86e30b, 0xf9a0b6720aaf6522},
    {0xb94470938fa89bce, 0xf808e40e8d5b3e6a}, {0xe7958cb87392c2c2, 0xb60b1d1230b20e05},
    {0x90bd77f3483bb9b9, 0xb1c6f22b5e6f48c3}, {0xb4ecd5f01a4aa828, 0x1e38aeb6360b1af4},
    {0xe2280b6c20dd5232, 0x25c6da63c38de1b1}, {0x8d590723948a535f, 0x579c487e5a38ad0f},
    {0xb0af48ec79ace837, 0x2d835a9df0c6d852}, {0xdcdb1b2798182244, 0xf8e431456cf88e66},
    {0x8a08f0f8bf0f156b, 0x1b8e9ecb641b5900}, {0xac8b2d36eed2dac5, 0xe272467e3d222f40},
    {0xd7adf884aa879177, 0x5b0ed81dcc6abb10}, {0x86ccbb52ea94baea, 0x98e947129fc2b4ea},
    {0xa87fea27a539e9a5, 0x3f2398d747b36225}, {0xd29fe4b18e88640e, 0x8eec7f0d19a03aae},
    {0x83a3eeeef9153e89, 0x1953cf68300424ad}, {0xa48ceaaab75a8e2b, 0x5fa8c3423c052dd8},
    {0xcdb02555653131b6, 0x3792f412cb06794e}, {0x808e17555f3ebf11, 0xe2bbd88bbee40bd1},
    {0xa0b19d2ab70e6ed6, 0x5b6aceaeae9d0ec5}, {0xc8de047564d20a8b, 0xf245825a5a445276},
    {0xfb158592be068d2e, 0xeed6e2f0f0d56713}, {0x9ced737bb6c4183d, 0x55464dd69685606c},
    {0xc428d05aa4751e4c, 0xaa97e14c3c26b887}, {0xf53304714d9265df, 0xd53dd99f4b3066a9},
    {0x993fe2c6d07b7fab, 0xe546a8038efe402a}, {0xbf8fdb78849a5f96, 0xde98520472bdd034},
    {0xef73d256a5c0f77c, 0x963e66858f6d4441}, {0x95a8637627989aad, 0xdde7001379a44aa9},
    {0xbb127c53b17ec159, 0x5560c018580d5d53}, {0xe9d71b689dde71af, 0xaab8f01e6e10b4a7},
    {0x9226712162ab070d, 0xcab3961304ca70e9}, {0xb6b00d69bb55c8d1, 0x3d607b97c5fd0d23},
    {0xe45c10c42a2b3b05, 0x8cb89a7db77c506b}, {0x8eb98a7a9a5b04e3, 0x77f3608e92adb243},
    {0xb267ed1940f1c61c, 0x55f038b237591ed4}, {0xdf01e85f912e37a3, 0x6b6c46dec52f6689},
    {0x8b61313bbabce2c6, 0x2323ac4b3b3da016}, {0xae397d8aa96c1b77, 0xabec975e0a0d081b},
    {0xd9c7dced53c72255, 0x96e7bd358c904a22}, {0x881cea14545c7575, 0x7e50d64177da2e55},
    {0xaa242499697392d2, 0xdde50bd1d5d0b9ea}, {0xd4ad2dbfc3d07787, 0x955e4ec64b44e865},
    {0x84ec3c97da624ab4, 0xbd5af13bef0b113f}, {0xa6274bbdd0fadd61, 0xecb1ad8aeacdd58f},
    {0xcfb11ead453994ba, 0x67de18eda5814af3}, {0x81ceb32c4b43fcf4, 0x80eacf948770ced8},
    {0xa2425ff75e14fc31, 0xa1258379a94d028e}, {0xcad2f7f5359a3b3e, 0x096ee45813a04331},
    {0xfd87b5f28300ca0d, 0x8bca9d6e188853fd}, {0x9e74d1b791e07e48, 0x775ea264cf55347e},
    {0xc612062576589dda, 0x95364afe032a819e}, {0xf79687aed3eec551, 0x3a83ddbd83f52205},
    {0x9abe14cd44753b52, 0xc4926a9672793543}, {0xc16d9a0095928a27, 0x75b7053c0f178294},
    {0xf1c90080baf72cb1, 0x5324c68b12dd6339}, {0x971da05074da7bee, 0xd3f6fc16ebca5e04},
    {0xbce5086492111aea, 0x88f4bb1ca6bcf585}, {0xec1e4a7db69561a5, 0x2b31e9e3d06c32e6},
    {0x9392ee8e921d5d07, 0x3aff322e62439fd0}, {0xb877aa3236a4b449, 0x09befeb9fad487c3},
    {0xe69594bec44de15b, 0x4c2ebe687989a9b4}, {0x901d7cf73ab0acd9, 0x0f9d37014bf60a11},
    {0xb424dc35095cd80f, 0x538484c19ef38c95}, {0xe12e13424bb40e13, 0x2865a5f206b06fba},
    {0x8cbccc096f5088cb, 0xf93f87b7442e45d4}, {0xafebff0bcb24aafe, 0xf78f69a51539d749},
    {0xdbe6fecebdedd5be, 0xb573440e5a884d1c}, {0x89705f4136b4a597, 0x31680a88f8953031},
    {0xabcc77118461cefc, 0xfdc20d2b36ba7c3e}, {0xd6bf94d5e57a42bc, 0x3d32907604691b4d},
    {0x8637bd05af6c69b5, 0xa63f9a49c2c1b110}, {0xa7c5ac471b478423, 0x0fcf80dc33721d54},
    {0xd1b71758e219652b, 0xd3c36113404ea4a9}, {0x83126e978d4fdf3b, 0x645a1cac083126ea},
    {0xa3d70a3d70a3d70a, 0x3d70a3d70a3d70a4}, {0xcccccccccccccccc, 0xcccccccccccccccd},
    {0x8000000000000000, 0x0000000000000000}, {0xa000000000000000, 0x0000000000000000},
    {0xc800000000000000, 0x0000000000000000}, {0xfa00000000000000, 0x0000000000000000},
    {0x9c40000000000000, 0x0000000000000000}, {0xc350000000000000, 0x0000000000000000},
    {0xf424000000000000, 0x0000000000000000}, {0x9896800000000000, 0x0000000000000000},
    {0xbebc200000000000, 0x0000000000000000}, {0xee6b280000000000, 0x0000000000000000},
    {0x9502f90000000000, 0x0000000000000000}, {0xba43b74000000000, 0x0000000000000000},
    {0xe8d4a51000000000, 0x0000000000000000}, {0x9184e72a00000000, 0x0000000000000000},
    {0xb5e620f480000000, 0x0000000000000000}, {0xe35fa931a0000000, 0x0000000000000000},
    {0x8e1bc9bf04000000, 0x0000000000000000}, {0xb1a2bc2ec5000000, 0x0000000000000000},
    {0xde0b6b3a76400000, 0x0000000000000000}, {0x8ac7230489e80000, 0x0000000000000000},
    {0xad78ebc5ac620000, 0x0000000000000000}, {0xd8d726b7177a8000, 0x0000000000000000},
    {0x878678326eac9000, 0x0000000000000000}, {0xa968163f0a57b400, 0x0000000000000000},
    {0xd3c21bcecceda100, 0x0000000000000000}, {0x84595161401484a0, 0x0000000000000000},
    {0xa56fa5b99019a5c8, 0x0000000000000000}, {0xcecb8f27f4200f3a, 0x0000000000000000},
    {0x813f3978f8940984, 0x4000000000000000}, {0xa18f07d736b90be5, 0x5000000000000000},
    {0xc9f2c9cd04674ede, 0xa400000000000000}, {0xfc6f7c4045812296, 0x4d00000000000000},
    {0x9dc5ada82b70b59d, 0xf020000000000000}, {0xc5371912364ce305, 0x6c28000000000000},
    {0xf684df56c3e01bc6, 0xc732000000000000}, {0x9a130b963a6c115c, 0x3c7f400000000000},
    {0xc097ce7bc90715b3, 0x4b9f100000000000}, {0xf0bdc21abb48db20, 0x1e86d40000000000},
    {0x96769950b50d88f4, 0x1314448000000000}, {0xbc143fa4e250eb31, 0x17d955a000000000},
    {0xeb194f8e1ae525fd, 0x5dcfab0800000000}, {0x92efd1b8d0cf37be, 0x5aa1cae500000000},
    {0xb7abc627050305ad, 0xf14a3d9e40000000}, {0xe596b7b0c643c719, 0x6d9ccd05d0000000},
    {0x8f7e32ce7bea5c6f, 0xe4820023a2000000}, {0xb35dbf821ae4f38b, 0xdda2802c8a800000},
    {0xe0352f62a19e306e, 0xd50b2037ad200000}, {0x8c213d9da502de45, 0x4526f422cc340000},
    {0xaf298d050e4395d6, 0x9670b12b7f410000}, {0xdaf3f04651d47b4c, 0x3c0cdd765f114000},
    {0x88d8762bf324cd0f, 0xa5880a69fb6ac800}, {0xab0e93b6efee0053, 0x8eea0d047a457a00},
    {0xd5d238a4abe98068, 0x72a4904598d6d880}, {0x85a36366eb71f041, 0x47a6da2b7f864750},
    {0xa70c3c40a64e6c51, 0x999090b65f67d924}, {0xd0cf4b50cfe20765, 0xfff4b4e3f741cf6d},
    {0x82818f1281ed449f, 0xbff8f10e7a8921a5}, {0xa321f2d7226895c7, 0xaff72d52192b6a0e},
    {0xcbea6f8ceb02bb39, 0x9bf4f8a69f764491}, {0xfee50b7025c36a08, 0x02f236d04753d5b5},
    {0x9f4f2726179a2245, 0x01d762422c946591}, {0xc722f0ef9d80aad6, 0x424d3ad2b7b97ef6},
    {0xf8ebad2b84e0d58b, 0xd2e0898765a7deb3}, {0x9b934c3b330c8577, 0x63cc55f49f88eb30},
    {0xc2781f49ffcfa6d5, 0x3cbf6b71c76b25fc}, {0xf316271c7fc3908a, 0x8bef464e3945ef7b},
    {0x97edd871cfda3a56, 0x97758bf0e3cbb5ad}, {0xbde94e8e43d0c8ec, 0x3d52eeed1cbea318},
    {0xed63a231d4c4fb27, 0x4ca7aaa863ee4bde}, {0x945e455f24fb1cf8, 0x8fe8caa93e74ef6b},
    {0xb975d6b6ee39e436, 0xb3e2fd538e122b45}, {0xe7d34c64a9c85d44, 0x60dbbca87196b617},
    {0x90e40fbeea1d3a4a, 0xbc8955e946fe31ce}, {0xb51d13aea4a488dd, 0x6babab6398bdbe42},
    {0xe264589a4dcdab14, 0xc696963c7eed2dd2}, {0x8d7eb76070a08aec, 0xfc1e1de5cf543ca3},
    {0xb0de65388cc8ada8, 0x3b25a55f43294bcc}, {0xdd15fe86affad912, 0x49ef0eb713f39ebf},
    {0x8a2dbf142dfcc7ab, 0x6e3569326c784338}, {0xacb92ed9397bf996, 0x49c2c37f07965405},
    {0xd7e77a8f87daf7fb, 0xdc33745ec97be907}, {0x86f0ac99b4e8dafd, 0x69a028bb3ded71a4},
    {0xa8acd7c0222311bc, 0xc40832ea0d68ce0d}, {0xd2d80db02aabd62b, 0xf50a3fa490c30191},
    {0x83c7088e1aab65db, 0x792667c6da79e0fb}, {0xa4b8cab1a1563f52, 0x577001b891185939},
    {0xcde6fd5e09abcf26, 0xed4c0226b55e6f87}, {0x80b05e5ac60b6178, 0x544f8158315b05b5},
    {0xa0dc75f1778e39d6, 0x696361ae3db1c722}, {0xc913936dd571c84c, 0x03bc3a19cd1e38ea},
    {0xfb5878494ace3a5f, 0x04ab48a04065c724}, {0x9d174b2dcec0e47b, 0x62eb0d64283f9c77},
    {0xc45d1df942711d9a, 0x3ba5d0bd324f8395}, {0xf5746577930d6500, 0xca8f44ec7ee3647a},
    {0x9968bf6abbe85f20, 0x7e998b13cf4e1ecc}, {0xbfc2ef456ae276e8, 0x9e3fedd8c321a67f},
    {0xefb3ab16c59b14a2, 0xc5cfe94ef3ea101f}, {0x95d04aee3b80ece5, 0xbba1f1d158724a13},
    {0xbb445da9ca61281f, 0x2a8a6e45ae8edc98}, {0xea1575143cf97226, 0xf52d09d71a3293be},
    {0x924d692ca61be758, 0x593c2626705f9c57}, {0xb6e0c377cfa2e12e, 0x6f8b2fb00c77836d},
    {0xe498f455c38b997a, 0x0b6dfb9c0f956448}, {0x8edf98b59a373fec, 0x4724bd4189bd5ead},
    {0xb2977ee300c50fe7, 0x58edec91ec2cb658}, {0xdf3d5e9bc0f653e1, 0x2f2967b66737e3ee},
    {0x8b865b215899f46c, 0xbd79e0d20082ee75}, {0xae67f1e9aec07187, 0xecd8590680a3aa12},
    {0xda01ee641a708de9, 0xe80e6f4820cc9496}, {0x884134fe908658b2, 0x3109058d147fdcde},
    {0xaa51823e34a7eede, 0xbd4b46f0599fd416}, {0xd4e5e2cdc1d1ea96, 0x6c9e18ac7007c91b},
    {0x850fadc09923329e, 0x03e2cf6bc604ddb1}, {0xa6539930bf6bff45, 0x84db8346b786151d},
    {0xcfe87f7cef46ff16, 0xe612641865679a64}, {0x81f14fae158c5f6e, 0x4fcb7e8f3f60c07f},
    {0xa26da3999aef7749, 0xe3be5e330f38f09e}, {0xcb090c8001ab551c, 0x5cadf5bfd3072cc6},
    {0xfdcb4fa002162a63, 0x73d9732fc7c8f7f7}, {0x9e9f11c4014dda7e, 0x2867e7fddcdd9afb},
    {0xc646d63501a1511d, 0xb281e1fd541501b9}, {0xf7d88bc24209a565, 0x1f225a7ca91a4227},
    {0x9ae757596946075f, 0x3375788de9b06959}, {0xc1a12d2fc3978937, 0x0052d6b1641c83af},
    {0xf209787bb47d6b84, 0xc0678c5dbd23a49b}, {0x9745eb4d50ce6332, 0xf840b7ba963646e1},
    {0xbd176620a501fbff, 0xb650e5a93bc3d899}, {0xec5d3fa8ce427aff, 0xa3e51f138ab4cebf},
    {0x93ba47c980e98cdf, 0xc66f336c36b10138}, {0xb8a8d9bbe123f017, 0xb80b0047445d4185},
    {0xe6d3102ad96cec1d, 0xa60dc059157491e6}, {0x9043ea1ac7e41392, 0x87c89837ad68db30},
    {0xb454e4a179dd1877, 0x29babe4598c311fc}, {0xe16a1dc9d8545e94, 0xf4296dd6fef3d67b},
    {0x8ce2529e2734bb1d, 0x1899e4a65f58660d}, {0xb01ae745b101e9e4, 0x5ec05dcff72e7f90},
    {0xdc21a1171d42645d, 0x76707543f4fa1f74}, {0x899504ae72497eba, 0x6a06494a791c53a9},
    {0xabfa45da0edbde69, 0x0487db9d17636893}, {0xd6f8d7509292d603, 0x45a9d2845d3c42b7},
    {0x865b86925b9bc5c2, 0x0b8a2392ba45a9b3}, {0xa7f26836f282b732, 0x8e6cac7768d7141f},
    {0xd1ef0244af2364ff, 0x3207d795430cd927}, {0x8335616aed761f1f, 0x7f44e6bd49e807b9},
    {0xa402b9c5a8d3a6e7, 0x5f16206c9c6209a7}, {0xcd036837130890a1, 0x36dba887c37a8c10},
    {0x802221226be55a64, 0xc2494954da2c978a}, {0xa02aa96b06deb0fd, 0xf2db9baa10b7bd6d},
    {0xc83553c5c8965d3d, 0x6f92829494e5acc8}, {0xfa42a8b73abbf48c, 0xcb772339ba1f17fa},
    {0x9c69a97284b578d7, 0xff2a760414536efc}, {0xc38413cf25e2d70d, 0xfef5138519684abb},
    {0xf46518c2ef5b8cd1, 0x7eb258665fc25d6a}, {0x98bf2f79d5993802, 0xef2f773ffbd97a62},
    {0xbeeefb584aff8603, 0xaafb550ffacfd8fb}, {0xeeaaba2e5dbf6784, 0x95ba2a53f983cf39},
    {0x952ab45cfa97a0b2, 0xdd945a747bf26184}, {0xba756174393d88df, 0x94f971119aeef9e5},
    {0xe912b9d1478ceb17, 0x7a37cd5601aab85e}, {0x91abb422ccb812ee, 0xac62e055c10ab33b},
    {0xb616a12b7fe617aa, 0x577b986b314d600a}, {0xe39c49765fdf9d94, 0xed5a7e85fda0b80c},
    {0x8e41ade9fbebc27d, 0x14588f13be847308}, {0xb1d219647ae6b31c, 0x596eb2d8ae258fc9},
    {0xde469fbd99a05fe3, 0x6fca5f8ed9aef3bc}, {0x8aec23d680043bee, 0x25de7bb9480d5855},
    {0xada72ccc20054ae9, 0xaf561aa79a10ae6b}, {0xd910f7ff28069da4, 0x1b2ba1518094da05},
    {0x87aa9aff79042286, 0x90fb44d2f05d0843}, {0xa99541bf57452b28, 0x353a1607ac744a54},
    {0xd3fa922f2d1675f2, 0x42889b8997915ce9}, {0x847c9b5d7c2e09b7, 0x69956135febada12},
    {0xa59bc234db398c25, 0x43fab9837e699096}, {0xcf02b2c21207ef2e, 0x94f967e45e03f4bc},
    {0x8161afb94b44f57d, 0x1d1be0eebac278f6}, {0xa1ba1ba79e1632dc, 0x6462d92a69731733},
    {0xca28a291859bbf93, 0x7d7b8f7503cfdcff}, {0xfcb2cb35e702af78, 0x5cda735244c3d43f},
    {0x9defbf01b061adab, 0x3a0888136afa64a8}, {0xc56baec21c7a1916, 0x088aaa1845b8fdd1},
    {0xf6c69a72a3989f5b, 0x8aad549e57273d46}, {0x9a3c2087a63f6399, 0x36ac54e2f678864c},
    {0xc0cb28a98fcf3c7f, 0x84576a1bb416a7de}, {0xf0fdf2d3f3c30b9f, 0x656d44a2a11c51d6},
    {0x969eb7c47859e743, 0x9f644ae5a4b1b326}, {0xbc4665b596706114, 0x873d5d9f0dde1fef},
    {0xeb57ff22fc0c7959, 0xa90cb506d155a7eb}, {0x9316ff75dd87cbd8, 0x09a7f12442d588f3},
    {0xb7dcbf5354e9bece, 0x0c11ed6d538aeb30}, {0xe5d3ef282a242e81, 0x8f1668c8a86da5fb},
    {0x8fa475791a569d10, 0xf96e017d694487bd}, {0xb38d92d760ec4455, 0x37c981dcc395a9ad},
    {0xe070f78d3927556a, 0x85bbe253f47b1418}, {0x8c469ab843b89562, 0x93956d7478ccec8f},
    {0xaf58416654a6babb, 0x387ac8d1970027b3}, {0xdb2e51bfe9d0696a, 0x06997b05fcc0319f},
    {0x88fcf317f22241e2, 0x441fece3bdf81f04}, {0xab3c2fddeeaad25a, 0xd527e81cad7626c4},
    {0xd60b3bd56a5586f1, 0x8a71e223d8d3b075}, {0x85c7056562757456, 0xf6872d5667844e4a},
    {0xa738c6bebb12d16c, 0xb428f8ac016561dc}, {0xd106f86e69d785c7, 0xe13336d701beba53},
    {0x82a45b450226b39c, 0xecc0024661173474}, {0xa34d721642b06084, 0x27f002d7f95d0191},
    {0xcc20ce9bd35c78a5, 0x31ec038df7b441f5}, {0xff290242c83396ce, 0x7e67047175a15272},
    {0x9f79a169bd203e41, 0x0f0062c6e984d387}, {0xc75809c42c684dd1, 0x52c07b78a3e60869},
    {0xf92e0c3537826145, 0xa7709a56ccdf8a83}, {0x9bbcc7a142b17ccb, 0x88a66076400bb692},
    {0xc2abf989935ddbfe, 0x6acff893d00ea436}, {0xf356f7ebf83552fe, 0x0583f6b8c4124d44},
    {0x98165af37b2153de, 0xc3727a337a8b704b}, {0xbe1bf1b059e9a8d6, 0x744f18c0592e4c5d},
    {0xeda2ee1c7064130c, 0x1162def06f79df74}, {0x9485d4d1c63e8be7, 0x8addcb5645ac2ba9},
    {0xb9a74a0637ce2ee1, 0x6d953e2bd7173693}, {0xe8111c87c5c1ba99, 0xc8fa8db6ccdd0438},
    {0x910ab1d4db9914a0, 0x1d9c9892400a22a3}, {0xb54d5e4a127f59c8, 0x2503beb6d00cab4c},
    {0xe2a0b5dc971f303a, 0x2e44ae64840fd61e}, {0x8da471a9de737e24, 0x5ceaecfed289e5d3},
    {0xb10d8e1456105dad, 0x7425a83e872c5f48}, {0xdd50f1996b947518, 0xd12f124e28f7771a},
    {0x8a5296ffe33cc92f, 0x82bd6b70d99aaa70}, {0xace73cbfdc0bfb7b, 0x636cc64d1001550c},
    {0xd8210befd30efa5a, 0x3c47f7e05401aa4f}, {0x8714a775e3e95c78, 0x65acfaec34810a72},
    {0xa8d9d1535ce3b396, 0x7f1839a741a14d0e}, {0xd31045a8341ca07c, 0x1ede48111209a051},
    {0x83ea2b892091e44d, 0x934aed0aab460433}, {0xa4e4b66b68b65d60, 0xf81da84d56178540},
    {0xce1de40642e3f4b9, 0x36251260ab9d668f}, {0x80d2ae83e9ce78f3, 0xc1d72b7c6b42601a},
    {0xa1075a24e4421730, 0xb24cf65b8612f820}, {0xc94930ae1d529cfc, 0xdee033f26797b628},
    {0xfb9b7cd9a4a7443c, 0x169840ef017da3b2}, {0x9d412e0806e88aa5, 0x8e1f289560ee864f},
    {0xc491798a08a2ad4e, 0xf1a6f2bab92a27e3}, {0xf5b5d7ec8acb58a2, 0xae10af696774b1dc},
    {0x9991a6f3d6bf1765, 0xacca6da1e0a8ef2a}, {0xbff610b0cc6edd3f, 0x17fd090a58d32af4},
    {0xeff394dcff8a948e, 0xddfc4b4cef07f5b1}, {0x95f83d0a1fb69cd9, 0x4abdaf101564f98f},
    {0xbb764c4ca7a4440f, 0x9d6d1ad41abe37f2}, {0xea53df5fd18d5513, 0x84c86189216dc5ee},
    {0x92746b9be2f8552c, 0x32fd3cf5b4e49bb5}, {0xb7118682dbb66a77, 0x3fbc8c33221dc2a2},
    {0xe4d5e82392a40515, 0x0fabaf3feaa5334b}, {0x8f05b1163ba6832d, 0x29cb4d87f2a7400f},
    {0xb2c71d5bca9023f8, 0x743e20e9ef511013}, {0xdf78e4b2bd342cf6, 0x914da9246b255417},
    {0x8bab8eefb6409c1a, 0x1ad089b6c2f7548f}, {0xae9672aba3d0c320, 0xa184ac2473b529b2},
    {0xda3c0f568cc4f3e8, 0xc9e5d72d90a2741f}, {0x8865899617fb1871, 0x7e2fa67c7a658893},
    {0xaa7eebfb9df9de8d, 0xddbb901b98feeab8}, {0xd51ea6fa85785631, 0x552a74227f3ea566},
    {0x8533285c936b35de, 0xd53a88958f872760}, {0xa67ff273b8460356, 0x8a892abaf368f138},
    {0xd01fef10a657842c, 0x2d2b7569b0432d86}, {0x8213f56a67f6b29b, 0x9c3b29620e29fc74},
    {0xa298f2c501f45f42, 0x8349f3ba91b47b90}, {0xcb3f2f7642717713, 0x241c70a936219a74},
    {0xfe0efb53d30dd4d7, 0xed238cd383aa0111}, {0x9ec95d1463e8a506, 0xf4363804324a40ab},
    {0xc67bb4597ce2ce48, 0xb143c6053edcd0d6}, {0xf81aa16fdc1b81da, 0xdd94b7868e94050b},
    {0x9b10a4e5e9913128, 0xca7cf2b4191c8327}, {0xc1d4ce1f63f57d72, 0xfd1c2f611f63a3f1},
    {0xf24a01a73cf2dccf, 0xbc633b39673c8ced}, {0x976e41088617ca01, 0xd5be0503e085d814},
    {0xbd49d14aa79dbc82, 0x4b2d8644d8a74e19}, {0xec9c459d51852ba2, 0xddf8e7d60ed1219f},
    {0x93e1ab8252f33b45, 0xcabb90e5c942b504}, {0xb8da1662e7b00a17, 0x3d6a751f3b936244},
    {0xe7109bfba19c0c9d, 0x0cc512670a783ad5}, {0x906a617d450187e2, 0x27fb2b80668b24c6},
    {0xb484f9dc9641e9da, 0xb1f9f660802dedf7}, {0xe1a63853bbd26451, 0x5e7873f8a0396974},
    {0x8d07e33455637eb2, 0xdb0b487b6423e1e9}, {0xb049dc016abc5e5f, 0x91ce1a9a3d2cda63},
    {0xdc5c5301c56b75f7, 0x7641a140cc7810fc}, {0x89b9b3e11b6329ba, 0xa9e904c87fcb0a9e},
    {0xac2820d9623bf429, 0x546345fa9fbdcd45}, {0xd732290fbacaf133, 0xa97c177947ad4096},
    {0x867f59a9d4bed6c0, 0x49ed8eabcccc485e}, {0xa81f301449ee8c70, 0x5c68f256bfff5a75},
    {0xd226fc195c6a2f8c, 0x73832eec6fff3112}, {0x83585d8fd9c25db7, 0xc831fd53c5ff7eac},
    {0xa42e74f3d032f525, 0xba3e7ca8b77f5e56}, {0xcd3a1230c43fb26f, 0x28ce1bd2e55f35ec},
    {0x80444b5e7aa7cf85, 0x7980d163cf5b81b4}, {0xa0555e361951c366, 0xd7e105bcc3326220},
    {0xc86ab5c39fa63440, 0x8dd9472bf3fefaa8}, {0xfa856334878fc150, 0xb14f98f6f0feb952},
    {0x9c935e00d4b9d8d2, 0x6ed1bf9a569f33d4}, {0xc3b8358109e84f07, 0x0a862f80ec4700c9},
    {0xf4a642e14c6262c8, 0xcd27bb612758c0fb}, {0x98e7e9cccfbd7dbd, 0x8038d51cb897789d},
    {0xbf21e44003acdd2c, 0xe0470a63e6bd56c4}, {0xeeea5d5004981478, 0x1858ccfce06cac75},
    {0x95527a5202df0ccb, 0x0f37801e0c43ebc9}, {0xbaa718e68396cffd, 0xd30560258f54e6bb},
    {0xe950df20247c83fd, 0x47c6b82ef32a206a}, {0x91d28b7416cdd27e, 0x4cdc331d57fa5442},
    {0xb6472e511c81471d, 0xe0133fe4adf8e953}, {0xe3d8f9e563a198e5, 0x58180fddd97723a7},
    {0x8e679c2f5e44ff8f, 0x570f09eaa7ea7649}, {0xb201833b35d63f73, 0x2cd2cc6551e513db},
    {0xde81e40a034bcf4f, 0xf8077f7ea65e58d2}, {0x8b112e86420f6191, 0xfb04afaf27faf783},
    {0xadd57a27d29339f6, 0x79c5db9af1f9b564}, {0xd94ad8b1c7380874, 0x18375281ae7822bd},
    {0x87cec76f1c830548, 0x8f2293910d0b15b6}, {0xa9c2794ae3a3c69a, 0xb2eb3875504ddb23},
    {0xd433179d9c8cb841, 0x5fa60692a46151ec}, {0x849feec281d7f328, 0xdbc7c41ba6bcd334},
    {0xa5c7ea73224deff3, 0x12b9b522906c0801}, {0xcf39e50feae16bef, 0xd768226b34870a01},
    {0x81842f29f2cce375, 0xe6a1158300d46641}, {0xa1e53af46f801c53, 0x60495ae3c1097fd1},
    {0xca5e89b18b602368, 0x385bb19cb14bdfc5}, {0xfcf62c1dee382c42, 0x46729e03dd9ed7b6},
    {0x9e19db92b4e31ba9, 0x6c07a2c26a8346d2},
};

/* The shortest decimal that reads back as the same number, and among those the nearest,
 * the larger of two: d1.d2d3... x 10^e, the last digit not 0. */
typedef struct decimal {
    char digits[20];
    int n;
    int e;
} decimal;

/* The upper half of g * x. The last bit also says whether there is anything below it. */
static uint64_t scaled(ten g, uint64_t x) {
    uint64_t below = (uint64_t)((wide)g.lo * x >> 64);
    wide y = (wide)g.hi * x + below;
    return (uint64_t)(y >> 64) | ((uint64_t)y > 1);
}

/* m x 10^k is the number nearest to c x 2^q that is as short as possible (R.
 * Giulietti, "The Schubfach way to render doubles"). `lop`: c is a power of two, so
 * the number below is nearer than the one above. */
static uint64_t nearest_short(uint64_t c, int q, bool lop, int *k) {
    /* Where the range between the midpoints to the two neighbours ends, times four. */
    bool odd = c & 1;
    int e = (q * 1262611 - (lop ? 524031 : 0)) >> 22; /* log10 of the width */
    int h = q + ((-e * 1741647) >> 19) + 1;
    ten g = tens[-e - TEN_MIN];
    uint64_t low = scaled(g, (4 * c - 2 + lop) << h) + odd;
    uint64_t v = scaled(g, (4 * c) << h);
    uint64_t high = scaled(g, (4 * c + 2) << h) - odd;
    uint64_t s = v / 4;
    if (s >= 10) {
        uint64_t t = s / 10;
        bool down = low <= 40 * t, up = 40 * t + 40 <= high;
        if (down != up) {
            *k = e + 1;
            return t + up;
        }
    }
    *k = e;
    bool down = low <= 4 * s, up = 4 * s + 4 <= high;
    return s + (down != up ? up : v >= 4 * s + 2);
}

/* `v` is finite and positive. */
static decimal shortest(double v, bool is32) {
    uint64_t c, one;
    int field, q, k = 0;
    if (is32) {
        float f = (float)v;
        uint32_t b;
        memcpy(&b, &f, sizeof b);
        one = 1 << 23;
        c = b & (one - 1);
        field = (int)(b >> 23);
        q = (field > 0 ? field : 1) - 150;
    } else {
        uint64_t b;
        memcpy(&b, &v, sizeof b);
        one = 1ull << 52;
        c = b & (one - 1);
        field = (int)(b >> 52);
        q = (field > 0 ? field : 1) - 1075;
    }
    bool lop = c == 0 && field > 1;
    c |= field > 0 ? one : 0;
    uint64_t m;
    if (q <= 0 && q > -53 && (c & ((1ull << -q) - 1)) == 0) {
        m = c >> -q; /* a whole number */
    } else {
        m = nearest_short(c, q, lop, &k);
    }
    while (m % 10 == 0) {
        m /= 10;
        k++;
    }
    decimal d = {.n = 1};
    for (uint64_t x = m; x >= 10; x /= 10) {
        d.n++;
    }
    for (int i = d.n; i-- > 0; m /= 10) {
        d.digits[i] = (char)('0' + m % 10);
    }
    d.e = k + d.n - 1;
    return d;
}

/* `1`, `0.5`, `1e21`, `1.5e-9` (spec §14). `exp` asks for the
 * form with an exponent. */
static size_t float_text(char *out, double v, bool is32, bool exp) {
    char *p = out;
    if (isnan(v)) {
        memcpy(out, "nan", 3);
        return 3;
    }
    if (signbit(v)) {
        *p++ = '-';
        v = -v;
    }
    if (isinf(v)) {
        memcpy(p, "inf", 3);
        return (size_t)(p + 3 - out);
    }
    if (v == 0) {
        memcpy(p, "0e0", 3);
        return (size_t)(p + (exp ? 3 : 1) - out);
    }
    decimal d = shortest(v, is32);
    if (exp || d.e < -7 || d.e >= 21) {
        *p++ = d.digits[0];
        if (d.n > 1) {
            *p++ = '.';
            memcpy(p, d.digits + 1, (size_t)(d.n - 1));
            p += d.n - 1;
        }
        p += snprintf(p, 8, "e%d", d.e);
        return (size_t)(p - out);
    }
    if (d.e < 0) {
        *p++ = '0';
        *p++ = '.';
        for (int i = -1; i > d.e; i--) {
            *p++ = '0';
        }
        memcpy(p, d.digits, (size_t)d.n);
        return (size_t)(p + d.n - out);
    }
    for (int i = 0; i <= d.e || i < d.n; i++) {
        if (i == d.e + 1) {
            *p++ = '.';
        }
        *p++ = i < d.n ? d.digits[i] : '0';
    }
    return (size_t)(p - out);
}

size_t zx_float_text(uint8_t *out, double v, bool is32, bool exp) {
    return float_text((char *)out, v, is32, exp);
}

/* The same as `printf` with `%.*f` for `v` of at least 0: the nearest, or the even
 * one of two. 0 if it isn't simple. */
static size_t fixed(char *out, double v, int64_t digits) {
    uint64_t c;
    memcpy(&c, &v, sizeof c);
    int field = (int)(c >> 52), down = 1075 - (field > 0 ? field : 1);
    if (digits > 17 || down <= 0) {
        return 0;
    }
    c &= 0xfffffffffffff;
    c |= field > 0 ? 1ull << 52 : 0;
    uint64_t ten = 1;
    for (int64_t i = 0; i < digits; i++) {
        ten *= 10;
    }
    /* Below 2^110. */
    wide n = (wide)c * ten, whole = 0;
    if (down < 112) {
        wide half = (wide)1 << (down - 1), rest = n & (half + (half - 1));
        whole = n >> down;
        whole += rest > half || (rest == half && (whole & 1));
    }
    if (whole >> 64) {
        return 0;
    }
    uint64_t m = (uint64_t)whole;
    size_t len = (size_t)digits + 1;
    for (uint64_t x = m / ten; x >= 10; x /= 10) {
        len++;
    }
    char *p = out + len + (digits > 0);
    for (int64_t i = 0; i < digits; i++, m /= 10) {
        *--p = (char)('0' + m % 10);
    }
    if (digits > 0) {
        *--p = '.';
    }
    do {
        *--p = (char)('0' + m % 10);
        m /= 10;
    } while (p > out);
    return len + (digits > 0);
}

/* `printf` into `room` bytes: returns how many it wrote, without the zero byte. */
static size_t put(char *out, size_t room, double v, int64_t digits, bool exp) {
    int k = snprintf(out, room, exp ? "%.*e" : "%.*f", (int)digits, v);
    return k < 0 || room == 0 ? 0 : (size_t)k < room ? (size_t)k : room - 1;
}

/* `digits` digits after the point. With `exp` the C form of the exponent (`1.5e+03`)
 * becomes that of Zex (`1.5e3`). */
size_t zx_float_fixed(uint8_t *out, size_t room, double v, int64_t digits, bool exp) {
    char *b = (char *)out;
    if (!exp) {
        /* It writes at most 20 digits, the point and `digits` more. */
        size_t n = digits + 21 <= (int64_t)room ? fixed(b, v, digits) : 0;
        return n > 0 ? n : put(b, room, v, digits, false);
    }
    size_t n = put(b, room, v, digits, true);
    char *e = memchr(b, 'e', n);
    if (e == NULL) { /* cut off, or no number */
        return n;
    }
    char tail[8];
    /* `snprintf` wrote it: a sign and two or three digits, or less if it was cut off. */
    size_t k = (size_t)snprintf(tail, sizeof tail, "%d", (int)zx_decimal(e + 1));
    size_t left = room - (size_t)(e + 1 - b);
    k = k < left ? k : left;
    memcpy(e + 1, tail, k);
    return (size_t)(e + 1 - b) + k;
}

/* Both numbers are whole multiples of a power of two, so this is a remainder of integers, and
 * exact. It works on the bits and needs no order of rounding. */
double zx_fmod(double x, double y) {
    const uint64_t top = (uint64_t)1 << 63, one = (uint64_t)1 << 52, inf = (uint64_t)0x7FF << 52;
    uint64_t a, b;
    memcpy(&a, &x, sizeof a);
    memcpy(&b, &y, sizeof b);
    uint64_t sign = a & top;
    a &= ~top;
    b &= ~top;
    if (b == 0 || a >= inf || b > inf) {
        return x * y / (x * y); /* not a number */
    }
    if (a < b) { /* the bits are in the order of the values */
        return x;
    }
    /* A value is `m * 2^(e - 1075)`. The smallest numbers have no leading one, and the exponent 1. */
    int ea = (int)(a >> 52), eb = (int)(b >> 52);
    uint64_t ma = ea > 0 ? (a & (one - 1)) | one : a;
    uint64_t mb = eb > 0 ? (b & (one - 1)) | one : b;
    ea += ea == 0;
    eb += eb == 0;
    /* Fewer bits of `y` leave room for longer steps: a small whole number takes one division. */
    int left = ea - eb;
    int zeros = __builtin_ctzll(mb);
    zeros = zeros < left ? zeros : left;
    mb >>= zeros;
    eb += zeros;
    left -= zeros;
    int room = 11; /* above the 53 bits of `ma`, and then above those of `mb` */
    do {
        int k = left < room ? left : room;
        ma = (ma << k) % mb;
        left -= k;
        room = __builtin_clzll(mb);
    } while (left > 0 && ma != 0);
    if (ma != 0) {
        int up = __builtin_clzll(ma) - 11;
        if (up < eb) {
            ma = ((ma << up) & (one - 1)) | (uint64_t)(eb - up) << 52;
        } else {
            ma <<= eb - 1;
        }
    }
    ma |= sign;
    memcpy(&x, &ma, sizeof x);
    return x;
}

/* ----------------------------------------------------- floats from text */

/* What defines a `double` or a `float`. */
typedef struct form {
    int bits;     /* after the point */
    int least;    /* the exponent of the smallest numbers */
    int ties_lo, ties_hi; /* the powers of ten with which a tie is possible */
    uint64_t full; /* the exponent field of `inf` */
} form;

/* The number nearest to w x 10^q, as its bits without the sign; false if the table
 * doesn't say (D. Lemire, "Number parsing at a gigabyte per second"). */
static bool nearest(uint64_t w, int64_t q, form f, uint64_t *out) {
    if (w == 0 || q < TEN_MIN) {
        *out = 0;
        return true;
    }
    if (q > 308) {
        *out = f.full << f.bits;
        return true;
    }
    int lz = __builtin_clzll(w);
    w <<= lz;
    ten g = tens[q - TEN_MIN];
    if (q > 55 || q < -27) { /* rounded down here */
        g.hi -= g.lo == 0;
        g.lo--;
    }
    wide p = (wide)w * g.hi;
    uint64_t hi = (uint64_t)(p >> 64), lo = (uint64_t)p;
    if ((hi & (UINT64_MAX >> (f.bits + 3))) == UINT64_MAX >> (f.bits + 3)) {
        uint64_t more = (uint64_t)((wide)w * g.lo >> 64);
        lo += more;
        hi += lo < more;
    }
    if (lo == UINT64_MAX && (q < -27 || q > 55)) {
        return false;
    }
    int top = (int)(hi >> 63), by = top + 64 - f.bits - 3;
    uint64_t m = hi >> by;
    int e = (int)((217706 * q) >> 16) + 63 + top - lz - f.least;
    if (e <= 0) { /* below the normal numbers */
        if (1 - e >= 64) {
            *out = 0;
            return true;
        }
        m >>= 1 - e;
        m += m & 1;
        *out = m >> 1; /* may be the first normal one, whose field is 1 */
        return true;
    }
    if (lo <= 1 && q >= f.ties_lo && q <= f.ties_hi && (m & 3) == 1 && m << by == hi) {
        m--; /* a tie goes to the even one */
    }
    m += m & 1;
    m >>= 1;
    uint64_t one = 1ull << f.bits;
    if (m >= 2 * one) {
        m = one;
        e++;
    }
    *out = (uint64_t)e >= f.full ? f.full << f.bits : (uint64_t)e << f.bits | (m & (one - 1));
    return true;
}

/* The bits of the number nearest to a string known to be a number (`-1`, `.5`, `2.`,
 * `1e-9`), without its sign; false if only `strtod` can tell. */
static bool read_bits(const uint8_t *p, const uint8_t *end, form f, uint64_t *out) {
    uint64_t w = 0;
    int64_t q = 0;
    int n = 0; /* digits in `w` */
    bool after = false, cut = false;
    for (; p < end && (*p | 32) != 'e'; p++) {
        if (*p == '.') {
            after = true;
            continue;
        }
        if (n < 19) {
            w = w * 10 + (uint64_t)(*p - '0');
            n += w > 0;
            q -= after;
        } else {
            cut |= *p != '0';
            q += !after;
        }
    }
    if (p < end) {
        bool neg = *++p == '-';
        int64_t e = 0;
        for (p += neg || *p == '+'; p < end; p++) {
            e = e < 1000000000 ? e * 10 + (*p - '0') : e;
        }
        q += neg ? -e : e;
    }
    /* If digits were left out, the number is between `w` and `w + 1`. */
    uint64_t next;
    return nearest(w, q, f, out) && (!cut || (nearest(w + 1, q, f, &next) && next == *out));
}

#define ZX_PARSE(name, type, word, with, ...)             \
    type name(const uint8_t *p, size_t n) {               \
        bool minus = n > 0 && *p == '-';                  \
        uint64_t bits;                                    \
        type v;                                           \
        if (read_bits(p + minus, p + n, (form){__VA_ARGS__}, &bits)) { \
            word b = (word)bits;                          \
            memcpy(&v, &b, sizeof v);                     \
            return minus ? -v : v;                        \
        }                                                 \
        char few[64];                                     \
        char *b = n < sizeof few ? few : zx_alloc(n + 1); \
        memcpy(b, p, n);                                  \
        b[n] = '\0';                                       \
        v = with(b, NULL);                                \
        if (b != few) {                                   \
            free(b);                                      \
        }                                                 \
        return v;                                         \
    }
ZX_PARSE(zx_parse_float, double, uint64_t, strtod, 52, -1023, -4, 23, 0x7ff)
ZX_PARSE(zx_parse_float32, float, uint32_t, strtof, 23, -127, -17, 10, 0xff)

/* ---------------------------------------------------------------- std */

void zx_random(uint8_t *p, size_t n) {
    for (size_t k; n > 0; p += k, n -= k) {
        k = n < 256 ? n : 256;
        if (getentropy(p, k) != 0) {
            zx_panic_at("the system gives no random bytes", "");
        }
    }
}


int64_t zx_now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_REALTIME, &t);
    return (int64_t)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

void zx_sleep(int64_t ns) {
    if (ns <= 0) {
        return;
    }
    zx_out_flush();
    void (*sleeper)(int64_t) = __atomic_load_n(&zx_sleeper, __ATOMIC_RELAXED);
    if (sleeper != NULL) {
        sleeper(ns);
        return;
    }
    struct timespec t = {.tv_sec = (time_t)(ns / 1000000000), .tv_nsec = ns % 1000000000};
    while (nanosleep(&t, &t) != 0 && zx_errno() == EINTR) {
    }
}

/* `getenv` and `setenv` from two threads at once aren't safe (std.env). */
void zx_env_lock(bool on) {
    static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
    if (on) {
        pthread_mutex_lock(&lock);
    } else {
        pthread_mutex_unlock(&lock);
    }
}

ptrdiff_t zx_cwd(uint8_t *to, size_t n) {
    return getcwd((char *)to, n) == NULL ? -zx_errno() : (ptrdiff_t)strlen((char *)to);
}

/* ------------------------------------------------- files that are not ready */

uint32_t zx_look(int32_t fd, int what) {
    uint32_t (*f)(int32_t, int) = __atomic_load_n(&zx_io.look, __ATOMIC_ACQUIRE);
    return f != NULL ? f(fd, what) : 0;
}

/* The time left until `until`, for a `poll`. */
int zx_poll_ms(int64_t until) {
    if (until == INT64_MAX) {
        return -1;
    }
    int64_t ns = until - zx_steady_ns();
    int64_t ms = ns > 0 ? (ns + 999999) / 1000000 : 0;
    return ms > 1000000000 ? 1000000000 : (int)ms;
}

int32_t zx_ready_any(const int32_t *fds, const uint32_t *seen, int n, int what, int64_t until) {
    int32_t (*f)(const int32_t *, const uint32_t *, int, int, int64_t) =
        __atomic_load_n(&zx_io.ready, __ATOMIC_ACQUIRE);
    if (f != NULL) {
        return f(fds, seen, n, what, until);
    }
    struct pollfd p[2];
    for (int i = 0; i < n; i += 1) {
        p[i] = (struct pollfd){.fd = fds[i], .events = what == ZX_OUT ? POLLOUT : POLLIN};
    }
    zx_out_idle();
    for (;;) {
        int r = poll(p, (nfds_t)n, zx_poll_ms(until));
        if (r > 0) {
            /* An error of the file comes out of the operation itself. */
            return 0;
        }
        if (r < 0 && zx_errno() != EINTR && zx_errno() != EAGAIN) {
            return -zx_errno();
        }
        if (until != INT64_MAX && zx_steady_ns() >= until) {
            return -ETIMEDOUT;
        }
    }
}

int32_t zx_ready(int32_t fd, int what, uint32_t seen, int64_t until) {
    return zx_ready_any(&fd, &seen, 1, what, until);
}

/* Connections from before the first task, one bit each: there is no poller yet that
 * could record them. One that is missed (from another thread just now, or with a
 * higher number) only keeps its stack while it waits. */
static uint64_t early[1024];

static uint64_t *early_of(int32_t fd) {
    return fd >= 0 && (size_t)fd / 64 < sizeof early / sizeof *early ? &early[fd / 64] : NULL;
}

void zx_conn_early(void (*f)(int32_t fd)) {
    for (int32_t i = 0; i < (int32_t)(sizeof early / sizeof *early); i += 1) {
        uint64_t some = __atomic_load_n(&early[i], __ATOMIC_RELAXED);
        for (int32_t k = 0; some != 0; k += 1, some >>= 1) {
            if ((some & 1) != 0) {
                f(i * 64 + k);
            }
        }
    }
}

void zx_forget(int32_t fd) {
    void (*f)(int32_t) = __atomic_load_n(&zx_io.forget, __ATOMIC_ACQUIRE);
    if (f != NULL) {
        f(fd);
    } else if (early_of(fd) != NULL) {
        __atomic_and_fetch(early_of(fd), ~(1ULL << fd % 64), __ATOMIC_RELAXED);
    }
}

void zx_conn(int32_t fd, bool tcp) {
    void (*f)(int32_t, bool) = __atomic_load_n(&zx_io.conn, __ATOMIC_ACQUIRE);
    if (f != NULL) {
        f(fd, tcp);
    } else if (early_of(fd) != NULL) {
        __atomic_or_fetch(early_of(fd), 1ULL << fd % 64, __ATOMIC_RELAXED);
    }
}

void zx_dried(int32_t fd, uint32_t seen) {
    void (*f)(int32_t, uint32_t) = __atomic_load_n(&zx_io.dried, __ATOMIC_ACQUIRE);
    if (f != NULL) {
        f(fd, seen);
    }
}

bool zx_dry(int32_t fd, uint32_t seen) {
    bool (*f)(int32_t, uint32_t) = __atomic_load_n(&zx_io.dry, __ATOMIC_ACQUIRE);
    return f != NULL && f(fd, seen);
}

void zx_away(void (*f)(void *), void *arg) {
    void (*to)(void (*)(void *), void *) = __atomic_load_n(&zx_io.away, __ATOMIC_ACQUIRE);
    if (to != NULL) {
        to(f, arg);
    } else {
        f(arg);
    }
}

void zx_io_turn(void) {
    void (*f)(void) = __atomic_load_n(&zx_io.turn, __ATOMIC_ACQUIRE);
    if (f != NULL) {
        f();
    }
}

void zx_leave_now(void) {
    void (*f)(void) = __atomic_load_n(&zx_io.leave, __ATOMIC_ACQUIRE);
    if (f != NULL) {
        f();
    }
}

bool zx_pause(int64_t ns) {
    void (*f)(int64_t) = __atomic_load_n(&zx_sleeper, __ATOMIC_RELAXED);
    if (f != NULL) {
        f(ns);
    }
    return f != NULL;
}

static int32_t open_now(const char *path, bool to_write) {
    int how = to_write ? O_WRONLY | O_CREAT | O_TRUNC : O_RDONLY;
    int f;
    do {
        f = open(path, how | O_CLOEXEC, 0666);
    } while (f < 0 && zx_errno() == EINTR);
    return f < 0 ? -zx_errno() : f;
}

typedef struct file_call {
    const char *path;
    bool to_write;
    int32_t file;
    uint8_t *at;
    size_t n;
    ptrdiff_t r;
} file_call;

static void open_away(void *arg) {
    file_call *c = arg;
    c->r = open_now(c->path, c->to_write);
}

int32_t zx_open(int8_t *path, bool to_write) {
    file_call c = {.path = (const char *)path, .to_write = to_write};
    zx_away(open_away, &c);
    return (int32_t)c.r;
}

void zx_close(int32_t file) {
    zx_forget(file);
    close(file);
}

/* More than this at once is an error on some systems. */
#define ZX_MOST ((size_t)1 << 30)

static ptrdiff_t read_now(int32_t file, uint8_t *to, size_t n) {
    ssize_t k;
    do {
        k = read(file, to, n < ZX_MOST ? n : ZX_MOST);
    } while (k < 0 && zx_errno() == EINTR);
    return k < 0 ? -zx_errno() : k;
}

static void read_away(void *arg) {
    file_call *c = arg;
    c->r = read_now(c->file, c->at, c->n);
}

#if defined(_WIN32)
static bool does_block(int32_t file) {
    zx_w_file f;
    return !zx_w_get(file, &f) || (f.flags & ZX_W_NONBLOCK) == 0;
}
#else
static bool does_block(int32_t file) { return (fcntl(file, F_GETFL) & O_NONBLOCK) == 0; }
#endif

/* Our end of a pipe doesn't block, a file does. */
ptrdiff_t zx_read(int32_t file, uint8_t *to, size_t n) {
    if (__atomic_load_n(&zx_io.away, __ATOMIC_ACQUIRE) != NULL && does_block(file)) {
        file_call c = {.file = file, .at = to, .n = n};
        zx_away(read_away, &c);
        return c.r;
    }
    for (;;) {
        uint32_t seen = zx_look(file, ZX_IN);
        ptrdiff_t k = read_now(file, to, n);
        if (k != -EAGAIN && k != -EWOULDBLOCK) {
            return k;
        }
        int32_t r = zx_ready(file, ZX_IN, seen, INT64_MAX);
        if (r == ZX_LEAVES) {
            zx_leave_now();
        } else if (r < 0) {
            return r;
        }
    }
}

static int32_t write_now(int32_t file, const uint8_t *from, size_t n) {
    while (n > 0) {
        ssize_t k = write(file, from, n < ZX_MOST ? n : ZX_MOST);
        if (k < 0 && zx_errno() != EINTR) {
            return -zx_errno();
        }
        if (k > 0) {
            from += k;
            n -= (size_t)k;
        }
    }
    return 0;
}

static void write_away(void *arg) {
    file_call *c = arg;
    c->r = write_now(c->file, c->at, c->n);
}

int32_t zx_write(int32_t file, uint8_t *from, size_t n) {
    file_call c = {.file = file, .at = from, .n = n};
    zx_away(write_away, &c);
    return (int32_t)c.r;
}

/* ------------------------------------------------- standard streams */

static uint8_t in_piece[1 << 16];
static size_t in_at, in_end;

#if defined(_WIN32)
/* Standard input is read by a thread of its own where nobody can say whether a read would wait:
 * at a console, and in a pipe that others opened. Whoever asked can leave, and what comes then is
 * for the next one who asks.
 *
 * While a read waits in a pipe, the system makes all others who do anything with this pipe wait
 * too, even a program that has it as its standard input and only starts. So from the first such
 * program on the thread looks again and again whether there is something (`zx_in_shared`). */
static struct {
    SRWLOCK lock;
    HANDLE thread;
    /* There is one to read, for the thread; it has been read, for the others. The second one
     * has a number, for `zx_ready`. */
    HANDLE wanted, read;
    int number;
    /* From the request until everything is taken. */
    bool busy;
    bool there;
    /* Somebody waits for it. */
    bool waits;
    /* The thread shall give up what it was asked for, unless somebody asks again. */
    bool stop;
    /* It may be in a read that waits; somebody stops this read. */
    bool reads, cut;
    /* Another program has the same input. */
    bool shared;
    ptrdiff_t got, taken;
    uint8_t piece[1 << 16];
} ahead = {.lock = SRWLOCK_INIT};

static bool in_is_pipe(HANDLE *h) {
    zx_w_file f;
    bool r = zx_w_get(0, &f) && f.kind == ZX_W_PIPE;
    *h = r ? f.h : NULL;
    return r;
}

/* For the thread: false if nobody wants it any more. */
static bool begin_ahead(void) {
    for (int turns = 0;; turns += 1) {
        HANDLE h;
        DWORD some = 0;
        AcquireSRWLockExclusive(&ahead.lock);
        bool now = !ahead.shared;
        ReleaseSRWLockExclusive(&ahead.lock);
        /* An error, or the end, is for the read. */
        bool there = now || !in_is_pipe(&h) || !PeekNamedPipe(h, NULL, 0, NULL, &some, NULL) ||
                     some > 0;
        AcquireSRWLockExclusive(&ahead.lock);
        bool go = !ahead.stop;
        if (!go) {
            ahead.busy = ahead.stop = false;
        }
        there = there && (!now || !ahead.shared);
        ahead.reads = go && there;
        ReleaseSRWLockExclusive(&ahead.lock);
        if (!go || there) {
            return go;
        }
        zx_w_nanosleep(&(struct timespec){.tv_nsec = turns < 4 ? 1000000 : 10000000}, NULL);
    }
}

static DWORD WINAPI read_ahead(void *arg) {
    (void)arg;
    for (;;) {
        WaitForSingleObject(ahead.wanted, INFINITE);
        for (bool again = true; again && begin_ahead();) {
            /* Not `read_now`, which goes on after `CancelSynchronousIo`. */
            ptrdiff_t k = zx_w_read(0, ahead.piece, sizeof ahead.piece);
            bool cut = k < 0 && zx_errno() == EINTR;
            k = k < 0 ? -zx_errno() : k;
            AcquireSRWLockExclusive(&ahead.lock);
            again = cut || (k <= 0 && ahead.cut);
            ahead.reads = ahead.cut = false;
            if (!again) {
                ahead.got = k;
                ahead.taken = 0;
                ahead.there = true;
                ahead.stop = false;
                SetEvent(ahead.read);
            }
            ReleaseSRWLockExclusive(&ahead.lock);
        }
    }
    return 0;
}

/* Another program is about to start with our standard input. What waits in a pipe has to stop.
 *
 * At a console nobody is kept waiting, and a read that is stopped there still takes the next line,
 * which is lost then. So it goes on, and this one line is for whoever asks next in this program.
 *
 * In a program without tasks a thread reads by itself, and nobody stops it. While it waits in a
 * pipe, starting another program with the same input waits too, until something comes. */
void zx_in_shared(void) {
    HANDLE h;
    AcquireSRWLockExclusive(&ahead.lock);
    ahead.shared = true;
    if (ahead.busy && !ahead.there && in_is_pipe(&h)) {
        ahead.stop = !ahead.waits;
        ahead.cut = ahead.reads;
        /* It may not be in the read yet. */
        for (int turns = 0; ahead.cut && turns < 200; turns += 1) {
            ReleaseSRWLockExclusive(&ahead.lock);
            CancelSynchronousIo(ahead.thread);
            Sleep(turns > 8);
            AcquireSRWLockExclusive(&ahead.lock);
        }
        ahead.cut = false;
    }
    ReleaseSRWLockExclusive(&ahead.lock);
}

/* 0, or the error. It is locked. */
static int start_ahead(void) {
    if (ahead.number > 0) {
        return 0;
    }
    ahead.wanted = CreateEventW(NULL, FALSE, FALSE, NULL);
    ahead.read = CreateEventW(NULL, TRUE, FALSE, NULL);
    HANDLE t = NULL;
    if (ahead.wanted != NULL && ahead.read != NULL) {
        t = CreateThread(NULL, (size_t)1 << 18, read_ahead, NULL, STACK_SIZE_PARAM_IS_A_RESERVATION,
                         NULL);
    }
    if (t == NULL) {
        int e = zx_w_errno(GetLastError());
        if (ahead.wanted != NULL) {
            CloseHandle(ahead.wanted);
        }
        if (ahead.read != NULL) {
            CloseHandle(ahead.read);
        }
        return -e;
    }
    ahead.thread = t;
    int n = zx_w_add(ahead.read, ZX_W_FILE, ZX_W_NONBLOCK);
    if (n < 0) {
        /* The thread waits for good; the next call starts another one. */
        return -zx_errno();
    }
    ahead.number = n;
    return 0;
}

static bool is_ahead(int kind) {
    AcquireSRWLockShared(&ahead.lock);
    bool r = ahead.busy || (ahead.shared && kind == ZX_W_PIPE);
    ReleaseSRWLockShared(&ahead.lock);
    return r;
}

static ptrdiff_t in_ahead(uint8_t *to, size_t n) {
    for (;;) {
        AcquireSRWLockExclusive(&ahead.lock);
        ptrdiff_t k = start_ahead();
        /* Before the look at `there`: what comes after it is reported. */
        uint32_t seen = k == 0 ? zx_look(ahead.number, ZX_IN) : 0;
        bool done = k != 0 || ahead.there;
        if (k == 0 && ahead.there) {
            k = ahead.got;
            if (k > 0) {
                k = (size_t)(k - ahead.taken) < n ? k - ahead.taken : (ptrdiff_t)n;
                memcpy(to, ahead.piece + ahead.taken, (size_t)k);
                ahead.taken += k;
            }
            if (ahead.got <= 0 || ahead.taken == ahead.got) {
                ahead.busy = ahead.there = false;
                ResetEvent(ahead.read);
            }
        } else if (!done) {
            ahead.stop = false;
            if (!ahead.busy) {
                ahead.busy = true;
                SetEvent(ahead.wanted);
            }
        }
        ahead.waits = !done;
        ReleaseSRWLockExclusive(&ahead.lock);
        if (done) {
            return k;
        }
        int32_t r = zx_ready(ahead.number, ZX_IN, seen, INT64_MAX);
        if (r < 0) {
            HANDLE h;
            AcquireSRWLockExclusive(&ahead.lock);
            ahead.waits = false;
            /* Not at a console, as in `zx_in_shared`. */
            ahead.stop = ahead.busy && !ahead.there && ahead.shared && in_is_pipe(&h);
            ReleaseSRWLockExclusive(&ahead.lock);
            return r;
        }
    }
}
#endif

/* Reads standard input, which we share with others and which blocks, so we ask first
 * whether there is anything. ZX_LEAVES: the waiter has to leave. */
static ptrdiff_t in_read(uint8_t *to, size_t n) {
    /* What was printed earlier, perhaps a question, comes out first. */
    zx_out_flush();
#if defined(_WIN32)
    zx_w_file f = {0};
    if (__atomic_load_n(&zx_io.ready, __ATOMIC_ACQUIRE) != NULL && zx_w_get(0, &f) &&
        (f.kind == ZX_W_CONSOLE || is_ahead(f.kind))) {
        /* A console doesn't say whether there is a whole line, and in a pipe that is shared even
         * the question may wait. */
        return in_ahead(to, n);
    }
#endif
    while (__atomic_load_n(&zx_io.ready, __ATOMIC_ACQUIRE) != NULL) {
        uint32_t seen = zx_look(0, ZX_IN);
        struct pollfd p = {.fd = 0, .events = POLLIN};
        if (poll(&p, 1, 0) != 0) {
            break;
        }
        int32_t r = zx_ready(0, ZX_IN, seen, INT64_MAX);
        if (r == ZX_LEAVES) {
            return r;
        }
        if (r < 0) {
            /* The system can't wait for such a file. */
#if defined(_WIN32)
            if (f.kind == ZX_W_PIPE) {
                return in_ahead(to, n);
            }
#endif
            file_call c = {.file = 0, .at = to, .n = n};
            zx_away(read_away, &c);
            return c.r;
        }
    }
    return read_now(0, to, n);
}

static ptrdiff_t in_more(void) {
    ptrdiff_t k = in_read(in_piece, sizeof in_piece);
    in_at = 0;
    in_end = k > 0 ? (size_t)k : 0;
    return k;
}

static ptrdiff_t read_stdin(uint8_t *to, size_t n) {
    if (n == 0) {
        return 0;
    }
    if (in_at == in_end) {
        if (n >= sizeof in_piece) {
            return in_read(to, n);
        }
        ptrdiff_t k = in_more();
        if (k <= 0) {
            return k;
        }
    }
    size_t k = in_end - in_at < n ? in_end - in_at : n;
    memcpy(to, in_piece + in_at, k);
    in_at += k;
    return (ptrdiff_t)k;
}

static ptrdiff_t read_line(uint8_t *to, size_t n) {
    size_t k = 0;
    while (k < n) {
        if (in_at == in_end) {
            ptrdiff_t more = in_more();
            if (more == ZX_LEAVES) {
                return more;
            }
            if (more <= 0) {
                break;
            }
        }
        size_t m = in_end - in_at < n - k ? in_end - in_at : n - k;
        uint8_t *end = memchr(in_piece + in_at, '\n', m);
        m = end == NULL ? m : (size_t)(end - (in_piece + in_at)) + 1;
        memcpy(to + k, in_piece + in_at, m);
        in_at += m;
        k += m;
        if (end != NULL) {
            break;
        }
    }
    return (ptrdiff_t)k;
}

/* One at a time has `in_piece`. A task may be suspended while holding it and continue on
 * another thread, so it is neither the lock of a FILE nor a mutex: those have to be released
 * by the thread that took them (macOS ignores it from another one). Tasks wait for each other
 * in `stdin_turn`, and here only for a thread that started reading before there were tasks. */
static pthread_mutex_t in_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t in_free = PTHREAD_COND_INITIALIZER;
static bool in_busy;

static void in_have(bool on) {
    pthread_mutex_lock(&in_lock);
    while (on && in_busy) {
        pthread_cond_wait(&in_free, &in_lock);
    }
    in_busy = on;
    if (!on) {
        pthread_cond_signal(&in_free);
    }
    pthread_mutex_unlock(&in_lock);
}

static ptrdiff_t in_turn(ptrdiff_t (*f)(uint8_t *, size_t), uint8_t *to, size_t n) {
    bool (*turn)(bool) = __atomic_load_n(&zx_io.stdin_turn, __ATOMIC_ACQUIRE);
    while (turn != NULL && !turn(true)) {
        zx_leave_now();
    }
    in_have(true);
    ptrdiff_t k = f(to, n);
    in_have(false);
    if (turn != NULL) {
        turn(false);
    }
    if (k == ZX_LEAVES) {
        zx_leave_now();
        return in_turn(f, to, n);
    }
    return k;
}

ptrdiff_t zx_read_stdin(uint8_t *to, size_t n) {
    return in_turn(read_stdin, to, n);
}

size_t zx_read_line(uint8_t *to, size_t n) {
    return (size_t)in_turn(read_line, to, n);
}

static int32_t stream_error(FILE *f) {
    see_pipe();
    int e = zx_errno();
    clearerr(f);
    return e == 0 ? -EIO : -e;
}

ptrdiff_t zx_write_std(bool to_err, uint8_t *from, size_t n) {
    FILE *f = to_err ? stderr : stdout;
#if defined(_WIN32)
    bool ok = fwrite(from, 1, n, f) == n && (memchr(from, '\n', n) == NULL || line_out(f));
    return ok ? (ptrdiff_t)n : stream_error(f);
#else
    return fwrite(from, 1, n, f) < n ? stream_error(f) : (ptrdiff_t)n;
#endif
}

int32_t zx_flush_stdout(void) {
    return fflush(stdout) != 0 ? stream_error(stdout) : 0;
}

size_t zx_error_text(int32_t e, uint8_t *to, size_t n) {
    const char *s;
    switch (-e) {
    case ENOENT:
        s = "no such file";
        break;
    case EACCES:
    case EPERM:
        s = "permission denied";
        break;
    default:
#if defined(_WIN32)
        s = zx_w_text(-e);
        s = s != NULL ? s : strerror(-e);
#else
        s = strerror(-e);
#endif
    }
    size_t k = 0;
    for (; k < n && s[k] != '\0'; k++) {
        to[k] = (uint8_t)tolower((unsigned char)s[k]);
    }
    return k;
}

/* ------------------------------------------------------------- program */

/* The arguments, without the program's name. */
static int32_t arg_count;
static char **arg_list;

int32_t zx_arg_count(void) {
    return arg_count;
}
int8_t *zx_arg(int32_t i) {
    return (int8_t *)arg_list[i];
}

#if !defined(_WIN32)
/* Opens /dev/null for each standard stream that is closed. Otherwise the first files that the
 * program opens get their numbers, and `print` writes into them. */
static void open_streams(void) {
    for (int i = 0; i < 3; i++) {
        if (fcntl(i, F_GETFD) == -1 && zx_errno() == EBADF) {
            /* The lowest free number, which is `i`. The other flags of a stream don't matter here. */
            if (open("/dev/null", O_RDWR) != i) {
                abort();
            }
        }
    }
}
#endif

static void start(void) {
#if defined(_WIN32)
    begin_streams();
#else
    open_streams();
#endif
    if (getentropy(zx_hash_key, sizeof zx_hash_key) != 0) {
        /* A key somebody could guess is no key. */
        fputs("the program cannot start: the system gives no random bytes\n", stderr);
        exit(101);
    }
#if !defined(_WIN32)
    signal(SIGPIPE, SIG_IGN); /* see `zx_print` */
#endif
    zx_run_here()->counted = true;
    watch_stack();
}

int zx_main(int argc, char **argv, int32_t (*run)(void)) {
#if defined(_WIN32)
    argv = zx_w_args(&argc);
#endif
    zx_program = argc > 0 ? argv[0] : "";
    arg_count = argc > 0 ? argc - 1 : 0;
    arg_list = argv + (argc > 0);
    start();
    int32_t code;
    if (!zx_try(run, &code)) {
        code = 101;
    }
    /* A thread that nobody waits for may be starting the first task right now. */
    void (*after)(void) = __atomic_load_n(&zx_after_main, __ATOMIC_ACQUIRE);
    if (after != NULL) {
        after();
    }
    if (zx_tasks_left) {
        zx_call_at_exit();
        _exit(zx_out_end(code));
    }
    return zx_out_end(code);
}

/* -------------------------------------------------------------- tests */

#if defined(_WIN32)
int64_t zx_steady_ns(void) { return zx_w_steady(); }

/* In the directory for temporary files, which others may write to as well: ours gets rules of its
 * own from the start, by which only the user, the system and administrators come in. */
int32_t zx_temp_dir(uint8_t *to, size_t n) {
    wchar_t w[MAX_PATH + 32];
    DWORD len = GetEnvironmentVariableW(L"TMPDIR", w, MAX_PATH);
    if (len == 0 || len >= MAX_PATH) {
        len = GetTempPathW(MAX_PATH, w);
    }
    if (len == 0 || len >= MAX_PATH) {
        return ENOENT;
    }
    if (w[len - 1] != L'\\' && w[len - 1] != L'/') {
        w[len++] = L'\\';
    }
    SECURITY_ATTRIBUTES own = {sizeof own, zx_w_only_us(), FALSE};
    if (own.lpSecurityDescriptor == NULL) {
        return zx_w_errno(GetLastError());
    }
    int e = EEXIST;
    for (int i = 0; e == EEXIST && i < 100; i += 1) {
        uint32_t x;
        zx_random((uint8_t *)&x, sizeof x);
        _snwprintf(w + len, 32, L"zex-test-%08x", (unsigned)x);
        e = CreateDirectoryW(w, &own) ? 0 : zx_w_errno(GetLastError());
    }
    LocalFree(own.lpSecurityDescriptor);
    char *s = e == 0 ? zx_w_narrow(w) : NULL;
    if (e == 0 && (s == NULL || strlen(s) >= n)) {
        RemoveDirectoryW(w);
        e = s == NULL ? ENOMEM : ENAMETOOLONG;
    }
    if (e == 0) {
        for (size_t i = 0; i <= strlen(s); i += 1) {
            to[i] = s[i] == '\\' ? '/' : (uint8_t)s[i];
        }
    }
    free(s);
    return e;
}

/* A link goes, not what it leads to. */
static void remove_all(const wchar_t *path, DWORD is) {
    if ((is & FILE_ATTRIBUTE_READONLY) != 0) {
        SetFileAttributesW(path, is & ~(DWORD)FILE_ATTRIBUTE_READONLY);
    }
    if ((is & FILE_ATTRIBUTE_DIRECTORY) == 0) {
        DeleteFileW(path);
        return;
    }
    size_t len = wcslen(path);
    wchar_t *one = malloc((len + MAX_PATH + 2) * sizeof *one);
    if (one != NULL && (is & FILE_ATTRIBUTE_REPARSE_POINT) == 0) {
        WIN32_FIND_DATAW f;
        memcpy(one, path, len * sizeof *one);
        wcscpy(one + len, L"\\*");
        HANDLE all = FindFirstFileW(one, &f);
        for (bool some = all != INVALID_HANDLE_VALUE; some; some = FindNextFileW(all, &f)) {
            if (wcscmp(f.cFileName, L".") != 0 && wcscmp(f.cFileName, L"..") != 0) {
                wcscpy(one + len + 1, f.cFileName);
                remove_all(one, f.dwFileAttributes);
            }
        }
        if (all != INVALID_HANDLE_VALUE) {
            FindClose(all);
        }
    }
    free(one);
    RemoveDirectoryW(path);
}

void zx_remove_tree(int8_t *path) {
    /* Absolute, so that what is below may be long. */
    wchar_t *w = zx_w_path((const char *)path);
    DWORD n = w != NULL ? GetFullPathNameW(w, 0, NULL, NULL) : 0;
    wchar_t *whole = n != 0 ? malloc((n + 8) * sizeof *whole) : NULL;
    if (whole != NULL) {
        bool plain = wcsncmp(w, L"\\\\", 2) != 0;
        wcscpy(whole, plain ? L"\\\\?\\" : L"");
        GetFullPathNameW(w, n, whole + wcslen(whole), NULL);
        DWORD is = GetFileAttributesW(whole);
        if (is != INVALID_FILE_ATTRIBUTES) {
            remove_all(whole, is);
        }
    }
    free(whole);
    free(w);
}
#else
int64_t zx_steady_ns(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (int64_t)t.tv_sec * 1000000000 + t.tv_nsec;
}

int32_t zx_temp_dir(uint8_t *to, size_t n) {
    zx_env_lock(true);
    const char *dir = getenv("TMPDIR");
    if (dir == NULL || dir[0] == '\0') {
        dir = "/tmp";
    }
    size_t len = strlen(dir);
    const char *slash = dir[len - 1] == '/' ? "" : "/";
    int k = snprintf((char *)to, n, "%s%szex-test-XXXXXX", dir, slash);
    zx_env_lock(false);
    if (k < 0 || (size_t)k >= n) {
        return ENAMETOOLONG;
    }
    return mkdtemp((char *)to) == NULL ? zx_errno() : 0;
}

static int remove_one(const char *path, const struct stat *s, int what, struct FTW *at) {
    (void)s;
    (void)what;
    (void)at;
    remove(path);
    return 0;
}

void zx_remove_tree(int8_t *path) {
    nftw((const char *)path, remove_one, 16, FTW_DEPTH | FTW_PHYS);
}
#endif

int zx_test_main(int argc, char **argv, int32_t (*init)(void), const zx_test_memory *m,
                 const zx_test *tests) {
#if defined(_WIN32)
    argv = zx_w_args(&argc);
#endif
    if (argc < 2) {
        fputs("this program is for `zex test` to run\n", stderr);
        return 2;
    }
    for (int i = 2; i < argc; i++) {
        /* What isn't an index would be a wild address. Only `zex test` knows how many there are. */
        size_t digits = strspn(argv[i], "0123456789");
        if (digits == 0 || digits > 9 || argv[i][digits] != '\0') {
            fprintf(stderr, "`%s` is not the index of a test\n", argv[i]);
            return 2;
        }
    }
#if defined(_WIN32)
    test_file = open(argv[1], O_WRONLY | O_APPEND, 0);
#else
    open_streams(); /* before `test_file` can get one of their numbers */
    test_file = open(argv[1], O_WRONLY | O_APPEND | O_CLOEXEC);
#endif
    test_program = true;
    test_main = zx_run_here();
    start();
    int32_t code;
    if (!zx_try(init, &code)) {
        fflush(stdout);
        return 101;
    }
    for (int i = 2; i < argc; i++) {
        const zx_test *t = &tests[zx_decimal(argv[i])];
        test_goes_on();
        if (t->skip != NULL) {
            test_says("skip\n");
            printf("skip  %s :: %s (%s)\n", t->module, t->name, t->skip);
            pthread_mutex_unlock(&test_lock);
            continue;
        }
        test_says("test\n");
        __atomic_store_n(&cur_test, t, __ATOMIC_RELEASE);
        pthread_mutex_unlock(&test_lock);
        pthread_mutex_lock(&report_lock);
        kept_allowed = false;
        kept_n = 0;
        takes_notes = true;
        pthread_mutex_unlock(&report_lock);
        int64_t from = steady_ms();
        m->begin();
        bool ok = zx_try(t->run, &code) && code == 0;
        int64_t took = steady_ms() - from;
        m->leave();
        zx_try(m->keep, &code);
        m->end(ok);
        /* Whoever was reporting for this test is done once we have the lock. */
        char *said = NULL;
        size_t said_len = 0;
        bool noted = false;
        pthread_mutex_lock(&report_lock);
        takes_notes = false;
        if (notes != NULL) {
#if defined(_WIN32)
            notes_text = zx_w_notes_end(notes, &notes_len);
#else
            fclose(notes);
#endif
            notes = NULL;
            said = notes_text;
            said_len = notes_len;
            noted = true;
        }
        pthread_mutex_unlock(&report_lock);
        test_goes_on();
        char *msg = test_msg;
        size_t len = test_msg_len;
        const char *loc = test_loc;
        test_msg = NULL;
        test_msg_len = 0;
        test_loc = NULL;
        if (noted && ok) {
            ok = false;
            free(msg);
            msg = said;
            len = said_len;
            loc = NULL;
        } else {
            free(said);
        }
        /* First: C can end the program at any moment (`_exit`), and `zex test` takes a
         * test without a result here for one that ended it. In that case its line is
         * missing, and no test has two. */
        test_says(ok ? "ok\n" : "fail\n");
        if (ok) {
            printf("ok    %s :: %s (%lldms)\n", t->module, t->name, (long long)took);
        } else {
            printf("FAIL  %s :: %s\n      ", t->module, t->name);
            if (msg != NULL) {
                fwrite(msg, 1, len, stdout);
            }
            printf("\n      at %s\n", loc != NULL && loc[0] != '\0' ? loc : t->loc);
        }
        fflush(stdout);
        __atomic_store_n(&cur_test, NULL, __ATOMIC_RELEASE);
        pthread_mutex_unlock(&test_lock);
        free(msg);
    }
    /* Not with 0 while somebody is ending the program with another code. */
    test_goes_on();
    pthread_mutex_unlock(&test_lock);
    return 0;
}

__attribute__((noinline)) int zx_errno(void) {
    __asm__ volatile("" ::: "memory");
    return errno;
}

__attribute__((noinline)) void zx_set_errno(int e) {
    __asm__ volatile("" ::: "memory");
    errno = e;
}
