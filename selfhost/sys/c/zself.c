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
 * of this file are in `src/lib.zex`, which also documents the results. */
#if defined(__APPLE__)
#define _DARWIN_C_SOURCE
#else
#define _GNU_SOURCE
#endif

#if defined(__APPLE__)
#include <copyfile.h>
#include <mach-o/dyld.h>
#include <sys/clonefile.h>
#endif
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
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
#if defined(__linux__)
#include <sys/syscall.h>
#endif
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#if defined(__APPLE__)
#include <crt_externs.h>
#endif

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
        if (r < 0 && errno == EAGAIN) {
            /* Another program that has this pipe or terminal made it non-blocking. */
            struct pollfd p = {file, POLLOUT, 0};
            poll(&p, 1, -1);
            continue;
        }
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
    to[10] = (int64_t)s->st_nlink;
}

/* `to` has room for 11 numbers; see `Meta` in src/lib.zex. */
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

/* All variables as `name=value`, each ending with a zero byte, and an empty
 * one at the end; to be freed with `zself_free`. NULL if out of memory. */
uint8_t *zself_vars(void) {
#if defined(__APPLE__)
    char **all = *_NSGetEnviron();
#else
    char **all = environ;
#endif
    size_t n = 1;
    for (char **v = all; v != NULL && *v != NULL; v++) {
        n += put_marked(*v, NULL, 0) + 1;
    }
    uint8_t *block = malloc(n);
    if (block == NULL) {
        return NULL;
    }
    uint8_t *to = block;
    for (char **v = all; v != NULL && *v != NULL; v++) {
        if (**v != 0) {
            size_t k = put_marked(*v, NULL, 0);
            put_marked(*v, to, k);
            to[k] = 0;
            to += k + 1;
        }
    }
    *to = 0;
    return block;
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

/* Nanoseconds, either since 1970 or from a clock that never goes back and stands still while the machine sleeps:
   a program must not run out of time because a lid was closed. */
int64_t zself_clock(bool since_1970) {
#ifdef __APPLE__
    clockid_t steady = CLOCK_UPTIME_RAW;
#else
    clockid_t steady = CLOCK_MONOTONIC;
#endif
    struct timespec t = {0, 0};
    clock_gettime(since_1970 ? CLOCK_REALTIME : steady, &t);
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

extern char **environ;

/* Becomes the program `args[0]` with the variables `env`, or its own if that is NULL. Unlike
 * `zself_become`, it searches the `PATH`, and a file of no known format is run by `/bin/sh`.
 * Only returns on an error. The new program keeps the signal mask. Not for a program with threads:
 * it changes `environ` without a lock. */
int32_t zself_exec(int8_t **args, int8_t **env) {
    zx_out_flush();
    /* As in `zself_become`. */
    signal(SIGPIPE, SIG_DFL);
    char **was = environ;
    if (env != NULL) {
        environ = (char **)env;
    }
    execvp((const char *)args[0], (char **)args);
    int e = errno;
    environ = was;
    signal(SIGPIPE, SIG_IGN);
    return -e;
}

int32_t zself_pid(void) { return (int32_t)getpid(); }

/* The current directory; returns its length in bytes. */
ptrdiff_t zself_cwd(uint8_t *to, size_t n) {
    char *d = getcwd(NULL, 0);
    if (d == NULL) {
        return -(ptrdiff_t)errno;
    }
    size_t k = put_marked(d, to, n);
    free(d);
    return (ptrdiff_t)k;
}

/* This program's file; returns the length of its path in bytes. On Linux links in it are followed,
 * on macOS it is the path that the program was started by. */
ptrdiff_t zself_exe(uint8_t *to, size_t n) {
#if defined(__APPLE__)
    char b[PATH_MAX];
    uint32_t room = sizeof b;
    if (_NSGetExecutablePath(b, &room) != 0) {
        return -ENAMETOOLONG;
    }
    return (ptrdiff_t)put_marked(b, to, n);
#else
    int8_t self[] = "/proc/self/exe";
    return zself_read_link(self, to, n);
#endif
}

/* The name that this program was started under, as `zself_exe` gives a path: nobody has followed
 * links in it. It is empty if there was none. */
extern const char *zx_program;
ptrdiff_t zself_started_as(uint8_t *to, size_t n) {
    return (ptrdiff_t)put_marked(zx_program, to, n);
}

/* Starts a program in a process group: `group`, or a new one of its own for 0. Everything
 * the program starts is in that group too, so all of it can be ended at once.
 *
 * `zx_os_spawn` has no way to say this, and setting the group afterwards is too late: the
 * program may have started others by then. Apart from the group this does the same: the
 * program gets the streams `how` names and no other file, no signal is blocked, `SIGPIPE`
 * ends it, and it is looked up in the `PATH` of `env`. */

/* From the runtime: what it knows about a file's number, which the system gives out again. */
void zx_forget(int32_t fd);

/* The values of `how`. */
enum { HOW_NONE = 1, HOW_PIPE = 2 };

/* A pipe that no other program gets, clear of the numbers of the streams. */
static int new_pipe(int p[2]) {
#if defined(__linux__)
    /* At once: another thread may be starting a program right now. */
    if (pipe2(p, O_CLOEXEC) != 0) {
        return errno;
    }
#else
    if (pipe(p) != 0) {
        return errno;
    }
    fcntl(p[0], F_SETFD, FD_CLOEXEC);
    fcntl(p[1], F_SETFD, FD_CLOEXEC);
#endif
    for (int i = 0; i < 2; i++) {
        if (p[i] < 3) {
            int f = fcntl(p[i], F_DUPFD_CLOEXEC, 3);
            if (f < 0) {
                return errno;
            }
            close(p[i]);
            p[i] = f;
        }
    }
    return 0;
}

static void close_pipe(int p[2]) {
    for (int i = 0; i < 2; i++) {
        if (p[i] >= 0) {
            close(p[i]);
            p[i] = -1;
        }
    }
}

/* Leaves the program only its streams. */
static int only_streams(posix_spawn_file_actions_t *f, const int32_t *how) {
    int e = 0;
#if defined(__APPLE__)
    /* POSIX_SPAWN_CLOEXEC_DEFAULT closes everything that isn't named. */
    for (int i = 0; i < 3 && e == 0; i++) {
        if (how[i] != HOW_NONE && how[i] != HOW_PIPE && fcntl(i, F_GETFD) >= 0) {
            e = posix_spawn_file_actions_addinherit_np(f, i);
        }
    }
#else
    (void)how;
    /* Our own files are closed on `exec`. Those that we were started with may not be, and
     * without `/proc` they stay open. */
    DIR *d = opendir("/proc/self/fd");
    if (d == NULL) {
        return 0;
    }
    for (struct dirent *x; e == 0 && (x = readdir(d)) != NULL;) {
        int n = atoi(x->d_name);
        if (n > 2 && n != dirfd(d) && (fcntl(n, F_GETFD) & FD_CLOEXEC) == 0) {
            e = posix_spawn_file_actions_addclose(f, n);
        }
    }
    closedir(d);
#endif
    return e;
}

static int spawn_at(pid_t *pid, const char *path, const posix_spawn_file_actions_t *f,
                    const posix_spawnattr_t *a, char **args, char **env) {
    int e = posix_spawn(pid, path, f, a, args, env);
    if (e != ENOEXEC) {
        return e;
    }
    /* A script that doesn't name its shell, which `execvp` runs with this one. */
    size_t n = 0;
    while (args[n] != NULL) {
        n++;
    }
    char **all = malloc((n + 2) * sizeof *all);
    if (all == NULL) {
        return ENOMEM;
    }
    all[0] = "/bin/sh";
    all[1] = (char *)path;
    memcpy(all + 2, args + 1, n * sizeof *all);
    e = posix_spawn(pid, all[0], f, a, all, env);
    free(all);
    return e;
}

/* As `execvp` does it, with the `PATH` in `env`. */
static int spawn_found(pid_t *pid, const posix_spawn_file_actions_t *f,
                       const posix_spawnattr_t *a, char **args, char **env) {
    if (args[0][0] == '\0') {
        return ENOENT;
    }
    if (strchr(args[0], '/') != NULL) {
        return spawn_at(pid, args[0], f, a, args, env);
    }
    const char *at = "/usr/bin:/bin";
    for (char **v = env; *v != NULL; v++) {
        at = strncmp(*v, "PATH=", 5) == 0 ? *v + 5 : at;
    }
    bool denied = false;
    for (;;) {
        char full[PATH_MAX];
        size_t n = strcspn(at, ":");
        int k = snprintf(full, sizeof full, "%.*s/%s", n > 0 ? (int)n : 1, n > 0 ? at : ".",
                         args[0]);
        int e = k < (int)sizeof full ? spawn_at(pid, full, f, a, args, env) : ENAMETOOLONG;
        denied = denied || e == EACCES;
        if (e != ENOENT && e != ENOTDIR && e != EACCES && e != ENAMETOOLONG) {
            return e;
        }
        if (at[n] == '\0') {
            return denied ? EACCES : e;
        }
        at += n + 1;
    }
}

/* The pid, or an error. `ends` gets our ends of the pipes, or -1. */
int32_t zself_spawn_in(int8_t **args, int8_t **env, int8_t *dir, int32_t *how, int32_t *ends,
                       int32_t group) {
    int pipes[3][2] = {{-1, -1}, {-1, -1}, {-1, -1}};
    posix_spawn_file_actions_t f;
    posix_spawnattr_t a;
    pid_t pid = -1;
    int e = posix_spawn_file_actions_init(&f);
    if (e != 0) {
        return -e;
    }
    e = posix_spawnattr_init(&a);
    if (e != 0) {
        posix_spawn_file_actions_destroy(&f);
        return -e;
    }
    for (int i = 0; i < 3 && e == 0; i++) {
        if (how[i] == HOW_PIPE) {
            e = new_pipe(pipes[i]);
            e = e != 0 ? e : posix_spawn_file_actions_adddup2(&f, pipes[i][i == 0 ? 0 : 1], i);
        } else if (how[i] == HOW_NONE) {
            e = posix_spawn_file_actions_addopen(&f, i, "/dev/null", i == 0 ? O_RDONLY : O_WRONLY,
                                                 0);
        }
    }
    if (e == 0 && dir != NULL) {
        e = posix_spawn_file_actions_addchdir_np(&f, (const char *)dir);
    }
    e = e != 0 ? e : only_streams(&f, how);
    sigset_t none, usual;
    sigemptyset(&none);
    sigemptyset(&usual);
    sigaddset(&usual, SIGPIPE);
    short flags = POSIX_SPAWN_SETSIGMASK | POSIX_SPAWN_SETSIGDEF | POSIX_SPAWN_SETPGROUP;
#if defined(__APPLE__)
    flags |= POSIX_SPAWN_CLOEXEC_DEFAULT;
#endif
    e = e != 0 ? e : posix_spawnattr_setsigmask(&a, &none);
    e = e != 0 ? e : posix_spawnattr_setsigdefault(&a, &usual);
    e = e != 0 ? e : posix_spawnattr_setpgroup(&a, group);
    e = e != 0 ? e : posix_spawnattr_setflags(&a, flags);
    if (e == 0) {
        /* If we were started with `SIGCHLD` ignored, the system would forget a program as
         * soon as it ends, and its number could belong to another one before a `kill`. */
        struct sigaction chld;
        if (sigaction(SIGCHLD, NULL, &chld) == 0 &&
            (chld.sa_handler == SIG_IGN || (chld.sa_flags & SA_NOCLDWAIT) != 0)) {
            signal(SIGCHLD, SIG_DFL);
        }
        /* What was printed earlier comes out first. */
        zx_out_flush();
        e = spawn_found(&pid, &f, &a, (char **)args, (char **)env);
    }
    posix_spawn_file_actions_destroy(&f);
    posix_spawnattr_destroy(&a);
    for (int i = 0; i < 3; i++) {
        int *ours = &pipes[i][i == 0 ? 1 : 0];
        ends[i] = -1;
        if (e == 0 && *ours >= 0) {
            /* The runtime waits for a pipe itself, so ours never blocks. */
            fcntl(*ours, F_SETFL, fcntl(*ours, F_GETFL) | O_NONBLOCK);
            zx_forget(*ours);
            ends[i] = *ours;
            *ours = -1;
        }
        close_pipe(pipes[i]);
    }
    return e != 0 ? -e : (int32_t)pid;
}

/* How a program that was started ended: `*signal_of` is the signal that ended it, plus 128
 * if it left a core, or 0, in which case the result is its exit code; or an error. Without
 * `wait`, `*signal_of` is -1 if it is still running. */
int32_t zself_end_of(int32_t pid, bool wait, int32_t *signal_of) {
    int s;
    pid_t r;
    AGAIN(r, waitpid(pid, &s, wait ? 0 : WNOHANG));
    *signal_of = r == 0 ? -1 : 0;
    if (r == 0) {
        return 0;
    }
    if (r < 0) {
        return -errno;
    }
    if (WIFSIGNALED(s)) {
        *signal_of = WTERMSIG(s) | (WCOREDUMP(s) ? 0x80 : 0);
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
    /* `link` of macOS would follow a link at `from`. */
    return linkat(AT_FDCWD, (const char *)from, AT_FDCWD, (const char *)to, 0) != 0 ? -errno : 0;
}

int32_t zself_symlink(int8_t *target, int8_t *at) {
    return symlink((const char *)target, (const char *)at) != 0 ? -errno : 0;
}

int32_t zself_make_fifo(int8_t *path, uint32_t mode) {
    return mkfifo((const char *)path, (mode_t)mode) != 0 ? -errno : 0;
}

/* Exchanges two files in one step: each name then stands for what the other one was. */
int32_t zself_swap(int8_t *a, int8_t *b) {
#if defined(__APPLE__)
    return renamex_np((const char *)a, (const char *)b, RENAME_SWAP) != 0 ? -errno : 0;
#else
    /* 2 is RENAME_EXCHANGE, which older headers lack. */
    long r = syscall(SYS_renameat2, AT_FDCWD, (const char *)a, AT_FDCWD, (const char *)b, 2);
    return r != 0 ? -errno : 0;
#endif
}

/* Copies a regular file with its mode; on macOS also with its times and attributes. */
int32_t zself_copy(int8_t *from, int8_t *to) {
    int a, b, e = 0;
    AGAIN(a, open((const char *)from, O_RDONLY | O_CLOEXEC));
    if (a < 0) {
        return -errno;
    }
    struct stat s, t;
    if (fstat(a, &s) != 0) {
        e = errno;
        close(a);
        return -e;
    }
#if defined(__APPLE__)
    if (fclonefileat(a, AT_FDCWD, (const char *)to, 0) == 0) {
        close(a);
        return 0;
    }
    /* Not on this file system, or something is there already. */
    if (errno != ENOTSUP && errno != EEXIST && errno != EXDEV) {
        e = errno;
        close(a);
        return -e;
    }
#endif
    AGAIN(b, open((const char *)to, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, s.st_mode & 07777));
    if (b < 0) {
        e = errno;
        close(a);
        return -e;
    }
    if (fstat(b, &t) != 0 || (S_ISREG(t.st_mode) && fchmod(b, s.st_mode & 07777) != 0)) {
        e = errno;
    }
#if defined(__APPLE__)
    if (e == 0 && fcopyfile(a, b, NULL, S_ISREG(t.st_mode) ? COPYFILE_ALL : COPYFILE_DATA) != 0) {
        e = errno;
    }
#else
    uint8_t part[1 << 16];
    ptrdiff_t n = 1;
    while (e == 0 && n > 0) {
        n = zself_read(a, part, sizeof part);
        e = n < 0 ? (int)-n : -zself_write(b, part, (size_t)n);
    }
#endif
    close(b);
    close(a);
    return -e;
}

/* Follows links, unlike `zself_look` with `of_link`. */
int32_t zself_set_path_mode(int8_t *path, uint32_t mode) {
    return chmod((const char *)path, (mode_t)mode) != 0 ? -errno : 0;
}

/* The time of access stays as it is. */
int32_t zself_set_modified(int8_t *path, int64_t sec, int64_t nsec) {
    struct timespec to[2] = {{.tv_nsec = UTIME_OMIT}, {.tv_sec = (time_t)sec, .tv_nsec = (long)nsec}};
    return utimensat(AT_FDCWD, (const char *)path, to, 0) != 0 ? -errno : 0;
}

/* Belongs to the process, so other threads that create files see it too. */
uint32_t zself_umask(uint32_t mask) {
    return (uint32_t)umask((mode_t)mask);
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
