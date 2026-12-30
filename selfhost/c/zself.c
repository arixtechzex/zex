/* What the compiler written in Zex needs from the system and cannot express in Zex.
 *
 * A stack. The parser and the later phases recurse into a tree that may be thousands
 * of levels deep (`limits.NESTING`, `limits.CHAIN`), and the main thread's stack is
 * 8 MiB on most systems. `zself_on_big_stack` runs a function on a thread with its
 * own stack and waits for it to end. Only one of the two threads runs at any time,
 * so nothing in the program or the runtime is shared between threads that run
 * concurrently.
 *
 * If that stack runs out: the runtime only watches the main thread's stack
 * (`watch_stack` in zex_rt.c). It would take a fault on another stack for a bad
 * pointer, and its handler could not even run without an alternate stack for this
 * thread (`sigaltstack` is per thread). The program would be killed by the signal,
 * which counts as a failure but prints nothing. So this stack has its own guard,
 * whose addresses are known here, and a handler that prints the same message as the
 * runtime and uses the same exit code. Any other fault goes to the previous handler.
 *
 * Files. `std.fs` cannot tell who owns a file, open one without following a link, or
 * take a lock that is shared or doesn't wait. The declarations for the second half
 * of this file are in `src/sys.zex`, which also documents the results. */
#if defined(__APPLE__)
#define _DARWIN_C_SOURCE
#else
#define _GNU_SOURCE
#endif

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/random.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#if !defined(MAP_NORESERVE)
#define MAP_NORESERVE 0
#endif

/* Below the stack. `zex build` makes the C compiler touch the pages of a
 * large frame in order from the top, at most 64 KiB apart, so the first
 * access beyond the stack lands in here. A multiple of every page size. */
#define GUARD ((size_t)1 << 20)
#define ALT ((size_t)1 << 16)

/* The guard of the stack in use; both are 0 if there is
 * none. Only written while no thread is on that stack. */
static uintptr_t guard_low, guard_end;
static struct sigaction old_segv, old_bus;

static void say(const char *s, size_t n) {
    while (n > 0) {
        ssize_t k = write(2, s, n);
        if (k <= 0) {
            return;
        }
        s += k;
        n -= (size_t)k;
    }
}

static void on_fault(int sig, siginfo_t *info, void *cx) {
    uintptr_t at = (uintptr_t)info->si_addr;
    if (at >= guard_low && at < guard_end) {
        static const char msg[] = "panic: stack overflow\n";
        /* Flush what was printed, unless the thread was in the middle of printing. */
        if (ftrylockfile(stdout) == 0) {
            fflush(stdout);
        }
        say(msg, sizeof msg - 1);
        _exit(101);
    }
    const struct sigaction *old = sig == SIGBUS ? &old_bus : &old_segv;
    if ((old->sa_flags & SA_SIGINFO) != 0) {
        old->sa_sigaction(sig, info, cx);
    } else if (old->sa_handler != SIG_DFL && old->sa_handler != SIG_IGN) {
        old->sa_handler(sig);
    } else {
        /* The same access faults again and ends the program. */
        signal(sig, SIG_DFL);
    }
}

typedef struct {
    void (*f)(void);
    /* The alternate stack. */
    void *alt;
    /* Why `f` did not run, or 0. */
    int error;
} job;

static void *on_thread(void *arg) {
    job *j = arg;
    stack_t st, was;
    memset(&st, 0, sizeof st);
    st.ss_sp = j->alt;
    st.ss_size = ALT;
    if (sigaltstack(&st, &was) != 0) {
        j->error = errno;
        return NULL;
    }
    j->f();
    sigaltstack(&was, NULL);
    return NULL;
}

static int start_and_wait(job *j, void *stack, size_t size) {
    pthread_attr_t a;
    int e = pthread_attr_init(&a);
    if (e != 0) {
        return e;
    }
    pthread_t t;
    e = pthread_attr_setstack(&a, stack, size);
    if (e == 0) {
        e = pthread_create(&t, &a, on_thread, j);
    }
    pthread_attr_destroy(&a);
    if (e == 0) {
        e = pthread_join(t, NULL);
    }
    return e != 0 ? e : j->error;
}

/* Runs `f` on a thread with a stack of `mib` MiB. Returns 0 if it ran to completion,
 * else a system error, in which case it did not run. A panic in `f` ends the program
 * with its message and exit code 101, as on the main thread, but without cleaning up
 * the frames. Must not be called from two threads at once, nor from within `f`. */
int zself_on_big_stack(void (*f)(void), int mib) {
    if (guard_end != 0) {
        return EBUSY;
    }
    if (mib < 1 || (size_t)mib > (SIZE_MAX >> 21)) {
        return EINVAL;
    }
    size_t size = (size_t)mib << 20;
    /* The system provides the pages one by one as they are touched. */
    int how = MAP_PRIVATE | MAP_ANON | MAP_NORESERVE;
    char *all = mmap(NULL, GUARD + size, PROT_READ | PROT_WRITE, how, -1, 0);
    if (all == MAP_FAILED) {
        return errno;
    }
    int e = 0;
    char *alt = mmap(NULL, ALT, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    if (alt == MAP_FAILED) {
        e = errno;
        munmap(all, GUARD + size);
        return e;
    }
    if (mprotect(all, GUARD, PROT_NONE) != 0) {
        e = errno;
    } else {
        struct sigaction sa;
        memset(&sa, 0, sizeof sa);
        sa.sa_sigaction = on_fault;
        sa.sa_flags = SA_SIGINFO | SA_ONSTACK;
        sigemptyset(&sa.sa_mask);
        guard_low = (uintptr_t)all;
        guard_end = guard_low + GUARD;
        bool segv = sigaction(SIGSEGV, &sa, &old_segv) == 0;
        bool bus = segv && sigaction(SIGBUS, &sa, &old_bus) == 0;
        if (bus) {
            job j = {f, alt, 0};
            e = start_and_wait(&j, all + GUARD, size);
        } else {
            e = errno;
        }
        if (bus) {
            sigaction(SIGBUS, &old_bus, NULL);
        }
        if (segv) {
            sigaction(SIGSEGV, &old_segv, NULL);
        }
        guard_low = 0;
        guard_end = 0;
    }
    munmap(alt, ALT);
    munmap(all, GUARD + size);
    return e;
}

/* -------------------------------------------------------------- files */

/* Errors are returned as the negative `errno`, as in zex_os.c. */

#define AGAIN(r, call)                                                                             \
    do {                                                                                           \
        r = call;                                                                                  \
    } while (r < 0 && errno == EINTR)

enum { HOW_READ = 1, HOW_WRITE = 2, HOW_ADD = 4, HOW_MAKE = 8, HOW_CUT = 16, HOW_NEW = 32, HOW_NO_LINK = 64 };

int32_t zself_open(int8_t *path, int32_t how, uint32_t mode) {
    int writes = how & (HOW_WRITE | HOW_ADD);
    int f = how & HOW_READ ? (writes ? O_RDWR : O_RDONLY) : O_WRONLY;
    f |= how & HOW_ADD ? O_APPEND : 0;
    f |= how & HOW_MAKE ? O_CREAT : 0;
    f |= how & HOW_CUT ? O_TRUNC : 0;
    f |= how & HOW_NEW ? O_CREAT | O_EXCL : 0;
    f |= how & HOW_NO_LINK ? O_NOFOLLOW : 0;
    int r;
    AGAIN(r, open((const char *)path, f | O_CLOEXEC, (mode_t)mode));
    return r < 0 ? -errno : r;
}

void zself_close(int32_t file) { close(file); }

ptrdiff_t zself_read(int32_t file, uint8_t *to, size_t n) {
    ssize_t r;
    AGAIN(r, read(file, to, n < (size_t)1 << 30 ? n : (size_t)1 << 30));
    return r < 0 ? -(ptrdiff_t)errno : r;
}

/* Writes all `n` bytes. */
int32_t zself_write(int32_t file, uint8_t *from, size_t n) {
    while (n > 0) {
        ssize_t r;
        AGAIN(r, write(file, from, n < (size_t)1 << 30 ? n : (size_t)1 << 30));
        if (r <= 0) {
            return r < 0 ? -errno : -EIO;
        }
        from += r;
        n -= (size_t)r;
    }
    return 0;
}

static void put_look(const struct stat *s, int64_t *to) {
    mode_t m = s->st_mode;
#if defined(__APPLE__)
    struct timespec t = s->st_mtimespec, c = s->st_ctimespec;
#else
    struct timespec t = s->st_mtim, c = s->st_ctim;
#endif
    to[0] = S_ISREG(m) ? 0 : S_ISDIR(m) ? 1 : S_ISLNK(m) ? 2 : 3;
    to[1] = m & 07777;
    to[2] = (int64_t)s->st_uid;
    to[3] = (int64_t)s->st_dev;
    to[4] = (int64_t)s->st_ino;
    to[5] = (int64_t)s->st_size;
    to[6] = (int64_t)t.tv_sec;
    to[7] = (int64_t)t.tv_nsec;
    to[8] = (int64_t)c.tv_sec;
    to[9] = (int64_t)c.tv_nsec;
}

/* `to` has room for 10 numbers; see `Meta` in src/sys.zex. */
int32_t zself_look(int8_t *path, bool of_link, int64_t *to) {
    struct stat s;
    const char *p = (const char *)path;
    if ((of_link ? lstat(p, &s) : stat(p, &s)) != 0) {
        return -errno;
    }
    put_look(&s, to);
    return 0;
}

int32_t zself_look_file(int32_t file, int64_t *to) {
    struct stat s;
    if (fstat(file, &s) != 0) {
        return -errno;
    }
    put_look(&s, to);
    return 0;
}

int32_t zself_set_mode(int32_t file, uint32_t mode) {
    int r;
    AGAIN(r, fchmod(file, (mode_t)mode));
    return r < 0 ? -errno : 0;
}

int32_t zself_lock(int32_t file, bool shared, bool wait) {
    int r;
    AGAIN(r, flock(file, (shared ? LOCK_SH : LOCK_EX) | (wait ? 0 : LOCK_NB)));
    return r < 0 ? -errno : 0;
}

int32_t zself_make_dir(int8_t *path, uint32_t mode) {
    return mkdir((const char *)path, (mode_t)mode) != 0 ? -errno : 0;
}

int32_t zself_remove_dir(int8_t *path) { return rmdir((const char *)path) != 0 ? -errno : 0; }

/* Names that are not UTF-8. A path is a `str` in Zex, but on most systems it can be
 * any bytes. So a byte that is not part of a character is turned into a character
 * of its own, a mark: U+10FF00 plus the byte, which is 0x80 or more. These are
 * private use characters without a meaning in names. If a name contains one anyway,
 * each of its four bytes gets a mark, so that two names never become the same
 * string. `zself_unmark` restores the bytes before the system sees the path, and
 * `zself_shown` returns the string that Rust would display (`to_string_lossy`). */

/* The number of bytes of the character at `s`. If it is not valid: the number of
 * bytes that belong to an incomplete one, at least 1, with `*good` set to false. */
static size_t one_char(const uint8_t *s, size_t n, bool *good) {
    uint8_t a = s[0];
    size_t want = a < 0x80 ? 1 : a < 0xC2 ? 0 : a < 0xE0 ? 2 : a < 0xF0 ? 3 : a < 0xF5 ? 4 : 0;
    *good = want == 1;
    if (want < 2) {
        return 1;
    }
    /* The valid range of the second byte: no overlong
     * forms, no surrogates, nothing above U+10FFFF. */
    uint8_t low = a == 0xE0 ? 0xA0 : a == 0xF0 ? 0x90 : 0x80;
    uint8_t high = a == 0xED ? 0x9F : a == 0xF4 ? 0x8F : 0xBF;
    size_t k = 1;
    while (k < want && k < n && s[k] >= low && s[k] <= high) {
        low = 0x80;
        high = 0xBF;
        k++;
    }
    *good = k == want;
    return k;
}

static bool is_mark(const uint8_t *s, size_t n) {
    return n >= 4 && s[0] == 0xF4 && s[1] == 0x8F && (s[2] == 0xBE || s[2] == 0xBF) && s[3] >= 0x80 && s[3] < 0xC0;
}

/* The name as a string; anything that does not fit in `to` is only counted. */
static size_t put_marked(const char *name, uint8_t *to, size_t room) {
    const uint8_t *s = (const uint8_t *)name;
    size_t n = strlen(name), out = 0;
    for (size_t i = 0; i < n;) {
        bool good;
        size_t k = one_char(s + i, n - i, &good);
        bool as_is = good && !is_mark(s + i, n - i);
        for (size_t j = i; j < i + k; j++) {
            uint8_t b = s[j];
            uint8_t mark[4] = {0xF4, 0x8F, (uint8_t)(0xBC | (b >> 6)), (uint8_t)(0x80 | (b & 0x3F))};
            size_t m = as_is ? 1 : 4;
            if (out + m <= room) {
                memcpy(to + out, as_is ? &b : mark, m);
            }
            out += m;
        }
        i += k;
    }
    return out;
}

/* Replaces the marks by their bytes again, in place. */
void zself_unmark(int8_t *path) {
    uint8_t *s = (uint8_t *)path;
    size_t n = strlen((const char *)path), out = 0;
    for (size_t i = 0; i < n;) {
        if (is_mark(s + i, n - i)) {
            s[out++] = (uint8_t)(((s[i + 2] & 3) << 6) | (s[i + 3] & 0x3F));
            i += 4;
        } else {
            s[out++] = s[i++];
        }
    }
    s[out] = 0;
}

/* The path with U+FFFD for each piece that is not UTF-8, in a block to be
 * freed with `zself_free`; NULL if out of memory. `path` has no marks. */
uint8_t *zself_shown(int8_t *path) {
    const uint8_t *s = (const uint8_t *)path;
    size_t n = strlen((const char *)path), out = 0;
    uint8_t *to = malloc(3 * n + 1);
    if (to == NULL) {
        return NULL;
    }
    for (size_t i = 0; i < n;) {
        bool good;
        size_t k = one_char(s + i, n - i, &good);
        size_t m = good ? k : 3;
        memcpy(to + out, good ? (const char *)s + i : "\xEF\xBF\xBD", m);
        out += m;
        i += k;
    }
    to[out] = 0;
    return to;
}

static int by_bytes(const void *a, const void *b) {
    return strcmp(*(char *const *)a, *(char *const *)b);
}

/* The names in a directory, without `.` and `..`, in byte order: each is followed
 * by a zero, and an empty one ends the list. Free the block with `zself_free`.
 * Returns NULL and sets `*code` if the directory cannot be opened. A later error
 * ends the list, like `filter_map(Result::ok)` in the Rust compiler, and sets
 * `*code` even though a block is returned; whoever removes the entries checks it. */
uint8_t *zself_list(int8_t *path, int32_t *code) {
    DIR *d = opendir((const char *)path);
    if (d == NULL) {
        *code = -errno;
        return NULL;
    }
    char **names = NULL;
    size_t n = 0, room = 0, bytes = 1;
    bool full = false;
    int ended = 0;
    while (!full) {
        errno = 0;
        struct dirent *e = readdir(d);
        if (e == NULL) {
            ended = errno;
            break;
        }
        if (strcmp(e->d_name, ".") == 0 || strcmp(e->d_name, "..") == 0) {
            continue;
        }
        if (n == room) {
            room = room == 0 ? 64 : 2 * room;
            char **more = realloc(names, room * sizeof *names);
            if (more == NULL) {
                full = true;
                break;
            }
            names = more;
        }
        names[n] = strdup(e->d_name);
        full = names[n] == NULL;
        if (!full) {
            bytes += put_marked(names[n], NULL, 0) + 1;
            n++;
        }
    }
    closedir(d);
    uint8_t *all = full ? NULL : malloc(bytes);
    if (all != NULL) {
        if (n > 1) {
            qsort(names, n, sizeof *names, by_bytes);
        }
        size_t at = 0;
        for (size_t i = 0; i < n; i++) {
            at += put_marked(names[i], all + at, bytes - at);
            all[at++] = 0;
        }
        all[at] = 0;
    }
    for (size_t i = 0; i < n; i++) {
        free(names[i]);
    }
    free(names);
    *code = all == NULL ? -ENOMEM : -ended;
    return all;
}

void zself_free(uint8_t *block) { free(block); }

/* The string for a path given as `n` bytes, none of them zero, in
 * a block to be freed with `zself_free`; NULL if out of memory. */
uint8_t *zself_marked(uint8_t *path, size_t n) {
    char *name = malloc(n + 1);
    if (name == NULL) {
        return NULL;
    }
    memcpy(name, path, n);
    name[n] = 0;
    size_t m = put_marked(name, NULL, 0);
    uint8_t *to = malloc(m + 1);
    if (to != NULL) {
        put_marked(name, to, m);
        to[m] = 0;
    }
    free(name);
    return to;
}

/* Returns the length of the link's target in bytes; `to` gets as many as fit. */
ptrdiff_t zself_read_link(int8_t *path, uint8_t *to, size_t n) {
    char b[4096];
    ssize_t r = readlink((const char *)path, b, sizeof b);
    if (r < 0) {
        return -(ptrdiff_t)errno;
    }
    if ((size_t)r == sizeof b) {
        return -ENAMETOOLONG;
    }
    b[r] = 0;
    return (ptrdiff_t)put_marked(b, to, n);
}

/* The path without links; returns its length in bytes. */
ptrdiff_t zself_real(int8_t *path, uint8_t *to, size_t n) {
    char *r = realpath((const char *)path, NULL);
    if (r == NULL) {
        return -(ptrdiff_t)errno;
    }
    size_t k = put_marked(r, to, n);
    free(r);
    return (ptrdiff_t)k;
}

/* The system's directory for temporary files if `TMPDIR` is not set. */
void zself_temp_dir(uint8_t *to, size_t n) {
#if defined(__APPLE__)
    size_t k = confstr(_CS_DARWIN_USER_TEMP_DIR, (char *)to, n);
    if (k > 1 && k <= n) {
        return;
    }
#endif
    static const char tmp[] = "/tmp";
    if (n >= sizeof tmp) {
        memcpy(to, tmp, sizeof tmp);
    }
}

uint32_t zself_uid(void) { return (uint32_t)geteuid(); }

int32_t zself_random(uint8_t *to, size_t n) { return getentropy(to, n) != 0 ? -errno : 0; }

/* The system's text for an error; returns its length in bytes. */
size_t zself_error_text(int32_t code, uint8_t *to, size_t n) {
    const char *s = strerror(code);
    size_t k = strlen(s);
    memcpy(to, s, k < n ? k : n);
    return k < n ? k : n;
}

/* Nanoseconds, either since 1970 or from a clock that never goes back. */
int64_t zself_clock(bool since_1970) {
    struct timespec t = {0, 0};
    clock_gettime(since_1970 ? CLOCK_REALTIME : CLOCK_MONOTONIC, &t);
    return (int64_t)t.tv_sec * 1000000000 + t.tv_nsec;
}

/* The end of `zex run`. */

/* From the runtime. */
void zx_out_flush(void);

/* Becomes the program `args[0]`, a path, keeping this process's environment
 * and the open files it inherited. Files opened by this process are all
 * closed on `exec`, which also releases its locks. Only returns on an error. */
int32_t zself_become(int8_t **args) {
    zx_out_flush();
    /* The runtime ignores it, and the new program would inherit that. */
    signal(SIGPIPE, SIG_DFL);
    sigset_t none, was;
    sigemptyset(&none);
    pthread_sigmask(SIG_SETMASK, &none, &was);
    execv((const char *)args[0], (char **)args);
    int e = errno;
    pthread_sigmask(SIG_SETMASK, &was, NULL);
    signal(SIGPIPE, SIG_IGN);
    return -e;
}

/* Waits for a program that was started. If a signal ended it, `*signal_of`
 * is that signal, else it is 0 and the exit code is returned; or an error. */
int32_t zself_end_of(int32_t pid, int32_t *signal_of) {
    int s;
    pid_t r;
    AGAIN(r, waitpid(pid, &s, 0));
    *signal_of = 0;
    if (r < 0) {
        return -errno;
    }
    if (WIFSIGNALED(s)) {
        *signal_of = WTERMSIG(s);
        return 0;
    }
    return WEXITSTATUS(s);
}

/* Whether the signal leaves a core dump if nothing handles it. */
bool zself_leaves_core(int32_t sig) {
    switch (sig) {
    case SIGQUIT:
    case SIGILL:
    case SIGTRAP:
    case SIGABRT:
    case SIGBUS:
    case SIGFPE:
    case SIGSEGV:
    case SIGSYS:
        return true;
    default:
        return false;
    }
}

/* Ends this process by the signal, as if nothing handled it. Returns if that doesn't end
 * it: for `SIGPIPE`, which the Rust compiler ignores too, and for signals that end nothing. */
void zself_end_by(int32_t sig) {
    if (sig == SIGPIPE) {
        return;
    }
    zx_out_flush();
    signal(sig, SIG_DFL);
    sigset_t only;
    sigemptyset(&only);
    sigaddset(&only, sig);
    pthread_sigmask(SIG_UNBLOCK, &only, NULL);
    raise(sig);
}

void zself_sleep(int64_t ns) {
    struct timespec t = {(time_t)(ns / 1000000000), (long)(ns % 1000000000)};
    while (nanosleep(&t, &t) != 0 && errno == EINTR) {
    }
}

int32_t zself_unlock(int32_t file) {
    int r;
    AGAIN(r, flock(file, LOCK_UN));
    return r < 0 ? -errno : 0;
}

int32_t zself_link(int8_t *from, int8_t *to) {
    return link((const char *)from, (const char *)to) != 0 ? -errno : 0;
}

/* When a file was created, without following a link: nanoseconds since
 * 1970. -1 if the file system does not know, or if it was before that. */
int64_t zself_born(int8_t *path) {
#if defined(__APPLE__)
    struct stat s;
    if (lstat((const char *)path, &s) != 0 || s.st_birthtimespec.tv_sec < 0) {
        return -1;
    }
    return (int64_t)s.st_birthtimespec.tv_sec * 1000000000 + s.st_birthtimespec.tv_nsec;
#elif defined(STATX_BTIME)
    struct statx s;
    if (statx(AT_FDCWD, (const char *)path, AT_SYMLINK_NOFOLLOW, STATX_BTIME, &s) != 0 ||
        (s.stx_mask & STATX_BTIME) == 0 || s.stx_btime.tv_sec < 0) {
        return -1;
    }
    return (int64_t)s.stx_btime.tv_sec * 1000000000 + s.stx_btime.tv_nsec;
#else
    (void)path;
    return -1;
#endif
}

/* Sets both times of a file to now. */
int32_t zself_used_now(int32_t file) { return futimens(file, NULL) != 0 ? -errno : 0; }

int32_t zself_cores(void) {
    long n = sysconf(_SC_NPROCESSORS_ONLN);
    return n < 1 ? 4 : n > 1024 ? 1024 : (int32_t)n;
}
