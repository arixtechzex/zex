/* What `std.fs` and `std.proc` need from the operating system. An error is
 * returned as a negative `errno`.
 *
 * Whatever asks the disk may take long, so a task gives it to another thread with
 * `zx_away` and is suspended: for that the arguments go into a struct, and `NAME_now`
 * does the work. Whatever waits for something else suspends by itself, and may leave
 * from here (`LEAVES` in zex_zir/src/ir.rs). */
#if defined(__APPLE__)
#define _DARWIN_C_SOURCE
#else
#define _GNU_SOURCE
#endif

#include "zex_rt.h"

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <pwd.h>
#include <signal.h>
#if defined(__APPLE__)
#include <spawn.h>
#endif
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/resource.h>
#include <sys/stat.h>
#if defined(__linux__)
#include <sys/syscall.h>
#endif
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#if defined(__APPLE__)
#include <mach-o/dyld.h>
#endif

extern char **environ;

#define AGAIN(r, call)                                                                             \
    do {                                                                                           \
        r = call;                                                                                  \
    } while (r < 0 && zx_errno() == EINTR)

/* A call with its arguments, for `zx_away`. */
typedef struct call {
    const char *path, *other;
    int32_t file, how;
    uint32_t mode;
    bool of_link;
    int64_t *to;
    uint8_t *at;
    size_t n;
    int64_t r;
    void *p;
} call;

#define AWAY(name, ...)                                                                            \
    call c = {__VA_ARGS__};                                                                        \
    zx_away(name##_now, &c)

/* -------------------------------------------------------------- files */

enum { HOW_READ = 1, HOW_WRITE = 2, HOW_ADD = 4, HOW_MAKE = 8, HOW_CUT = 16, HOW_NEW = 32 };

static void open_now(void *arg) {
    call *c = arg;
    int how = c->how;
    int writes = how & (HOW_WRITE | HOW_ADD);
    int f = how & HOW_READ ? (writes ? O_RDWR : O_RDONLY) : O_WRONLY;
    f |= how & HOW_ADD ? O_APPEND : 0;
    f |= how & HOW_MAKE ? O_CREAT : 0;
    f |= how & HOW_CUT ? O_TRUNC : 0;
    f |= how & HOW_NEW ? O_CREAT | O_EXCL : 0;
    int r;
    AGAIN(r, open(c->path, f | O_CLOEXEC, (mode_t)c->mode));
    c->r = r < 0 ? -zx_errno() : r;
}

int32_t zx_os_open(int8_t *path, int32_t how, uint32_t mode) {
    AWAY(open, .path = (const char *)path, .how = how, .mode = mode);
    return (int32_t)c.r;
}

int64_t zx_os_seek(int32_t file, int64_t to, bool from_here) {
    off_t r = lseek(file, (off_t)to, from_here ? SEEK_CUR : SEEK_SET);
    return r < 0 ? -zx_errno() : (int64_t)r;
}

static void sync_now(void *arg) {
    call *c = arg;
    int r;
#if defined(__APPLE__)
    /* `fsync` leaves the bytes in the disk's cache. */
    AGAIN(r, fcntl(c->file, F_FULLFSYNC));
    if (r == 0) {
        return;
    }
#endif
    AGAIN(r, fsync(c->file));
    c->r = r < 0 ? -zx_errno() : 0;
}

int32_t zx_os_sync(int32_t file) {
    AWAY(sync, .file = file);
    return (int32_t)c.r;
}

/* The pauses when asking again and again, since the system notifies nobody. */
#define FIRST_PAUSE 50000
#define LONGEST_PAUSE 20000000

static int64_t longer(int64_t ns) {
    return ns < LONGEST_PAUSE / 2 ? ns * 2 : LONGEST_PAUSE;
}

/* A task must not wait on a thread for a lock that another task holds: that one
 * may need the thread to continue. */
int32_t zx_os_lock(int32_t file, bool on) {
    int r;
    if (on) {
        for (int64_t ns = FIRST_PAUSE;; ns = longer(ns)) {
            AGAIN(r, flock(file, LOCK_EX | LOCK_NB));
            if (r == 0 || zx_errno() != EWOULDBLOCK) {
                return r < 0 ? -zx_errno() : 0;
            }
            if (!zx_pause(ns)) {
                break;
            }
        }
    }
    AGAIN(r, flock(file, on ? LOCK_EX : LOCK_UN));
    return r < 0 ? -zx_errno() : 0;
}

static int64_t kind_of(mode_t m) {
    return S_ISREG(m) ? 0 : S_ISDIR(m) ? 1 : S_ISLNK(m) ? 2 : 3;
}

static void put_info(const struct stat *s, int64_t *to) {
#if defined(__APPLE__)
    struct timespec t = s->st_mtimespec;
#else
    struct timespec t = s->st_mtim;
#endif
    to[0] = kind_of(s->st_mode);
    to[1] = (int64_t)s->st_size;
    to[2] = (int64_t)t.tv_sec * 1000 + t.tv_nsec / 1000000;
    to[3] = s->st_mode & 07777;
    to[4] = (int64_t)s->st_dev;
    to[5] = (int64_t)s->st_ino;
}

/* Kind, size, time of the last change in ms, mode, and which file it is. */
static void info_now(void *arg) {
    call *c = arg;
    struct stat s;
    if ((c->of_link ? lstat(c->path, &s) : stat(c->path, &s)) != 0) {
        c->r = -zx_errno();
        return;
    }
    put_info(&s, c->to);
}

int32_t zx_os_info(int8_t *path, bool of_link, int64_t *to) {
    AWAY(info, .path = (const char *)path, .of_link = of_link, .to = to);
    return (int32_t)c.r;
}

int32_t zx_os_file_info(int32_t file, int64_t *to) {
    struct stat s;
    if (fstat(file, &s) != 0) {
        return -zx_errno();
    }
    put_info(&s, to);
    return 0;
}

int32_t zx_os_set_mode(int32_t file, uint32_t mode) {
    return fchmod(file, (mode_t)mode) != 0 ? -zx_errno() : 0;
}

static void real_now(void *arg) {
    call *c = arg;
    char *r = realpath(c->path, NULL);
    if (r == NULL) {
        c->r = -zx_errno();
        return;
    }
    size_t k = strlen(r);
    if (k <= c->n) {
        memcpy(c->at, r, k);
    }
    free(r);
    c->r = k <= c->n ? (int64_t)k : -ENAMETOOLONG;
}

int32_t zx_os_real(int8_t *path, uint8_t *to, size_t n) {
    AWAY(real, .path = (const char *)path, .at = to, .n = n);
    return (int32_t)c.r;
}

static void make_dir_now(void *arg) {
    call *c = arg;
    c->r = mkdir(c->path, 0777) != 0 ? -zx_errno() : 0;
}

int32_t zx_os_make_dir(int8_t *path) {
    AWAY(make_dir, .path = (const char *)path);
    return (int32_t)c.r;
}

static void remove_now(void *arg) {
    call *c = arg;
    const char *p = c->path;
    struct stat s;
    if (lstat(p, &s) != 0 || (S_ISDIR(s.st_mode) ? rmdir(p) : unlink(p)) != 0) {
        c->r = -zx_errno();
    }
}

int32_t zx_os_remove(int8_t *path) {
    AWAY(remove, .path = (const char *)path);
    return (int32_t)c.r;
}

/* Removes `name` in the directory `at`. Links are removed and not followed, even if
 * somebody puts one there meanwhile. */
static int remove_in(int at, const char *name) {
    int e = unlinkat(at, name, 0) == 0 ? 0 : zx_errno();
    if (e == 0 || (e != EISDIR && e != EPERM)) {
        return e;
    }
    int f = openat(at, name, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    if (f < 0) {
        return zx_errno() == ENOTDIR || zx_errno() == ELOOP ? e : zx_errno();
    }
    DIR *d = fdopendir(f);
    if (d == NULL) {
        e = zx_errno();
        close(f);
        return e;
    }
    e = 0;
    /* What is removed while a directory is being read may hide other names, so it is read again
     * after each time that something was removed. A name that is already gone, because another
     * process removed it, is skipped; it is no reason to read again, since a file system may keep
     * listing a name that it doesn't find. If more is left, the directory can't be removed, and
     * that is the error. */
    bool again = true;
    while (e == 0 && again) {
        again = false;
        rewinddir(d);
        while (e == 0) {
            zx_set_errno(0);
            struct dirent *x = readdir(d);
            if (x == NULL) {
                /* Whether the directory is gone, only its removal can tell. */
                e = zx_errno() == ENOENT ? 0 : zx_errno();
                break;
            }
            if (strcmp(x->d_name, ".") != 0 && strcmp(x->d_name, "..") != 0) {
                e = remove_in(f, x->d_name);
                if (e == ENOENT) {
                    e = 0;
                } else {
                    again = true;
                }
            }
        }
    }
    closedir(d);
    if (e == 0 && unlinkat(at, name, AT_REMOVEDIR) != 0) {
        e = zx_errno();
    }
    return e;
}

static void remove_all_now(void *arg) {
    call *c = arg;
    int e = remove_in(AT_FDCWD, c->path);
    c->r = e == ENOENT ? 0 : -e;
}

int32_t zx_os_remove_all(int8_t *path) {
    AWAY(remove_all, .path = (const char *)path);
    return (int32_t)c.r;
}

static void rename_now(void *arg) {
    call *c = arg;
    c->r = rename(c->path, c->other) != 0 ? -zx_errno() : 0;
}

int32_t zx_os_rename(int8_t *from, int8_t *to) {
    AWAY(rename, .path = (const char *)from, .other = (const char *)to);
    return (int32_t)c.r;
}

/* A directory being read, and the names read ahead: each has its kind
 * before it and a zero after it. */
typedef struct dir {
    DIR *d;
    /* `end`: there are no more; `e`: the error that came then. */
    int e;
    bool end;
    size_t at, n;
    char names[8192];
} dir;

static void dir_open_now(void *arg) {
    call *c = arg;
    dir *d = c->p;
    d->d = opendir(c->path);
    d->e = d->d == NULL ? zx_errno() : 0;
}

/* The directory, or null with the error in `e`. */
void *zx_os_dir_open(int8_t *path, int32_t *e) {
    dir *d = malloc(sizeof *d);
    if (d == NULL) {
        *e = -ENOMEM;
        return NULL;
    }
    d->at = d->n = 0;
    d->end = false;
    AWAY(dir_open, .path = (const char *)path, .p = d);
    *e = -d->e;
    if (d->d == NULL) {
        free(d);
        return NULL;
    }
    return d;
}

static char kind_of_entry(DIR *d, const struct dirent *x) {
    switch (x->d_type) {
    case DT_REG:
        return 0;
    case DT_DIR:
        return 1;
    case DT_LNK:
        return 2;
    case DT_UNKNOWN: {
        struct stat s;
        int r = fstatat(dirfd(d), x->d_name, &s, AT_SYMLINK_NOFOLLOW);
        return r != 0 ? 3 : (char)kind_of(s.st_mode);
    }
    default:
        return 3;
    }
}

static void dir_next_now(void *arg) {
    dir *d = ((call *)arg)->p;
    d->at = d->n = 0;
    while (sizeof d->names - d->n >= sizeof((struct dirent *)0)->d_name + 2) {
        zx_set_errno(0);
        struct dirent *x = readdir(d->d);
        if (x == NULL) {
            d->e = zx_errno();
            d->end = true;
            return;
        }
        if (strcmp(x->d_name, ".") == 0 || strcmp(x->d_name, "..") == 0) {
            continue;
        }
        size_t k = strlen(x->d_name) + 1;
        d->names[d->n] = kind_of_entry(d->d, x);
        memcpy(&d->names[d->n + 1], x->d_name, k);
        d->n += k + 1;
    }
}

/* The next name, valid until the next call; null at the end. */
uint8_t *zx_os_dir_next(void *p, int32_t *e, int32_t *kind) {
    dir *d = p;
    if (d->at == d->n && !d->end) {
        AWAY(dir_next, .p = d);
    }
    *e = 0;
    if (d->at == d->n) {
        *e = -d->e;
        return NULL;
    }
    char *name = &d->names[d->at + 1];
    *kind = d->names[d->at];
    d->at += strlen(name) + 2;
    return (uint8_t *)name;
}

void zx_os_dir_close(void *p) {
    closedir(((dir *)p)->d);
    free(p);
}

/* ---------------------------------------------------------- processes */

enum { IO_SAME, IO_NONE, IO_PIPE };

static void close_both(int p[2]) {
    for (int i = 0; i < 2; i++) {
        if (p[i] >= 0) {
            close(p[i]);
        }
    }
}

/* Neither end gets the number of a standard stream, even if this program has closed one:
 * what is printed later would go into the pipe, or a new stream would take its place. */
static int pipe_of(int p[2]) {
#if defined(__linux__)
    /* Atomically: another thread may be starting a program right now, which would keep it. */
    if (pipe2(p, O_CLOEXEC) != 0) {
        return zx_errno();
    }
#else
    if (pipe(p) != 0) {
        return zx_errno();
    }
    fcntl(p[0], F_SETFD, FD_CLOEXEC);
    fcntl(p[1], F_SETFD, FD_CLOEXEC);
#endif
    int e = 0;
    for (int i = 0; i < 2 && e == 0; i++) {
        if (p[i] < 3) {
            int f = fcntl(p[i], F_DUPFD_CLOEXEC, 3);
            if (f < 0) {
                e = zx_errno();
            } else {
                close(p[i]);
                p[i] = f;
            }
        }
    }
    for (int i = 0; i < 2 && e != 0; i++) {
        close(p[i]);
        p[i] = -1;
    }
    return e;
}

/* ------------------------------------------------------------ signals */

/* Who asked for which: our end of a pipe whose other end a task reads. Never removed. */
#define MOST_LISTENERS 64
static struct {
    int32_t which;
    int to;
} listeners[MOST_LISTENERS];
static int32_t listeners_n;

static const int SIGNALS[] = {SIGINT, SIGTERM, SIGHUP};

static void on_signal(int sig) {
    int e = zx_errno();
    int32_t n = __atomic_load_n(&listeners_n, __ATOMIC_ACQUIRE);
    for (uint8_t i = 0; i < 3; i++) {
        for (int32_t k = 0; k < n && SIGNALS[i] == sig; k++) {
            if ((listeners[k].which & 1 << i) != 0) {
                /* If it is full there is more than enough to read. */
                ssize_t w = write(listeners[k].to, &i, 1);
                (void)w;
            }
        }
    }
    zx_set_errno(e);
}

/* From now on the signals in `which` (one bit for each of SIGNALS) come out of the
 * pipe this returns, each as its number there, and do nothing else. */
int32_t zx_os_signals(int32_t which) {
    static int32_t lock;
    int p[2];
    int e = pipe_of(p);
    if (e != 0) {
        return -e;
    }
    for (int i = 0; i < 2; i++) {
        fcntl(p[i], F_SETFL, fcntl(p[i], F_GETFL) | O_NONBLOCK);
        zx_forget(p[i]);
    }
    while (__atomic_exchange_n(&lock, 1, __ATOMIC_ACQUIRE) != 0) {
    }
    int32_t n = listeners_n;
    if (n < MOST_LISTENERS) {
        listeners[n].which = which;
        listeners[n].to = p[1];
        __atomic_store_n(&listeners_n, n + 1, __ATOMIC_RELEASE);
    }
    __atomic_store_n(&lock, 0, __ATOMIC_RELEASE);
    if (n == MOST_LISTENERS) {
        close_both(p);
        return -EMFILE;
    }
    struct sigaction a = {.sa_handler = on_signal, .sa_flags = SA_RESTART | SA_ONSTACK};
    sigfillset(&a.sa_mask);
    for (int i = 0; i < 3; i++) {
        if ((which & 1 << i) != 0) {
            sigaction(SIGNALS[i], &a, NULL);
        }
    }
    return p[0];
}

#if !defined(__APPLE__)
/* Closes every file from `first` on: a new program gets those it is given and no
 * others, not even one that C code opened or that this program was started with. Runs
 * in the child, so without `opendir`, which allocates. */
static void close_from(int first) {
#if defined(__linux__)
#if !defined(SYS_close_range)
#define SYS_close_range 436 /* the same on every machine that zex builds for */
#endif
    if (syscall(SYS_close_range, (unsigned)first, ~0U, 0U) == 0) {
        return;
    }
    /* Before Linux 5.9, or not allowed here. */
    int d = open("/proc/self/fd", O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    if (d >= 0) {
        /* An entry: its number (8 bytes), offset (8), length (2), kind (1) and name. */
        _Alignas(8) char rows[2048];
        long n;
        while ((n = syscall(SYS_getdents64, d, rows, sizeof rows)) > 0) {
            for (long at = 0; at < n;) {
                uint16_t size;
                memcpy(&size, rows + at + 16, sizeof size);
                int f = 0;
                const char *c = rows + at + 19;
                for (; *c >= '0' && *c <= '9'; c++) {
                    f = f * 10 + (*c - '0');
                }
                if (*c == '\0' && f >= first && f != d) {
                    close(f);
                }
                at += size;
            }
        }
        close(d);
        if (n == 0) {
            return;
        }
    }
#endif
    /* No `/proc` either: as far as this program may open files now. */
    struct rlimit most;
    int end = getrlimit(RLIMIT_NOFILE, &most) == 0 && most.rlim_cur < 1 << 20 ? (int)most.rlim_cur
                                                                               : 1 << 20;
    for (int f = first; f < end; f++) {
        close(f);
    }
}

/* Only what is allowed between `fork` and `exec`. */
static _Noreturn void become(char **args, char **env, const char *dir, const int32_t *how,
                             int pipes[3][2], int tell) {
    int e = 0;
    for (int i = 0; i < 3 && e == 0; i++) {
        if (how[i] == IO_PIPE) {
            e = dup2(pipes[i][i == 0 ? 0 : 1], i) < 0 ? zx_errno() : 0;
        } else if (how[i] == IO_NONE) {
            int f = open("/dev/null", i == 0 ? O_RDONLY : O_WRONLY);
            e = f < 0 || (f != i && dup2(f, i) < 0) ? zx_errno() : 0;
            if (f > 2) {
                close(f);
            }
        }
    }
    if (e == 0 && dir != NULL && chdir(dir) != 0) {
        e = zx_errno();
    }
    /* `tell` is needed until the other program is there: it becomes the first after the
     * streams, and everything after it is closed. */
    if (e == 0 && tell != 3) {
        if (dup2(tell, 3) < 0 || fcntl(3, F_SETFD, FD_CLOEXEC) < 0) {
            e = zx_errno();
        } else {
            tell = 3;
        }
    }
    if (e == 0) {
        close_from(4);
        /* What is ignored stays so in the new program. */
        signal(SIGPIPE, SIG_DFL);
        for (int i = 0; i < 3 && listeners_n > 0; i++) {
            struct sigaction a;
            if (sigaction(SIGNALS[i], NULL, &a) == 0 && a.sa_handler == on_signal) {
                signal(SIGNALS[i], SIG_DFL);
            }
        }
        sigset_t none;
        sigemptyset(&none);
        sigprocmask(SIG_SETMASK, &none, NULL);
        if (env != NULL) {
            environ = env;
        }
        execvp(args[0], args);
        e = zx_errno();
    }
    ssize_t k = write(tell, &e, sizeof e);
    (void)k;
    _exit(127);
}
#endif

#if defined(__APPLE__)
/* macOS has no `pipe2`, `accept4` or SOCK_CLOEXEC: a file exists for a moment before
 * it is marked to be closed in a new program, and another thread may start one just
 * then. So a program gets the files that are named here and no others. The system
 * starts it itself, which also saves the copy of this one that `fork` makes. */
static int start_named(char **args, char **env, const char *dir, const int32_t *how,
                       int pipes[3][2], pid_t *pid) {
    posix_spawn_file_actions_t f;
    posix_spawnattr_t a;
    int e = posix_spawn_file_actions_init(&f);
    if (e != 0) {
        return e;
    }
    e = posix_spawnattr_init(&a);
    if (e != 0) {
        posix_spawn_file_actions_destroy(&f);
        return e;
    }
    for (int i = 0; i < 3 && e == 0; i++) {
        /* A pipe may have the number of another stream: move it out of the way first. */
        int *mine = &pipes[i][i == 0 ? 0 : 1];
        if (how[i] == IO_PIPE && *mine < 3) {
            int n = fcntl(*mine, F_DUPFD_CLOEXEC, 3);
            e = n < 0 ? zx_errno() : 0;
            close(*mine);
            *mine = n;
        }
    }
    for (int i = 0; i < 3 && e == 0; i++) {
        /* A stream that is closed here is closed there too. */
        e = how[i] == IO_PIPE   ? posix_spawn_file_actions_adddup2(&f, pipes[i][i == 0 ? 0 : 1], i)
            : how[i] == IO_NONE ? posix_spawn_file_actions_addopen(
                                      &f, i, "/dev/null", i == 0 ? O_RDONLY : O_WRONLY, 0)
            : fcntl(i, F_GETFD) >= 0 ? posix_spawn_file_actions_addinherit_np(&f, i)
                                     : 0;
    }
    if (e == 0 && dir != NULL) {
        e = posix_spawn_file_actions_addchdir_np(&f, dir);
    }
    sigset_t none, usual;
    sigemptyset(&none);
    sigemptyset(&usual);
    /* What is ignored stays so in the new program. */
    sigaddset(&usual, SIGPIPE);
    posix_spawnattr_setsigmask(&a, &none);
    posix_spawnattr_setsigdefault(&a, &usual);
    posix_spawnattr_setflags(&a, POSIX_SPAWN_CLOEXEC_DEFAULT | POSIX_SPAWN_SETSIGMASK |
                                     POSIX_SPAWN_SETSIGDEF);
    /* Nobody changes the environment meanwhile. */
    zx_env_lock(true);
    if (e != 0) {
    } else if (env == NULL || strchr(args[0], '/') != NULL) {
        e = posix_spawnp(pid, args[0], &f, &a, args, env != NULL ? env : environ);
    } else {
        /* `PATH` is that of the new program, which `posix_spawnp` doesn't look at. */
        const char *at = "/usr/bin:/bin";
        for (char **v = env; *v != NULL; v++) {
            at = strncmp(*v, "PATH=", 5) == 0 ? *v + 5 : at;
        }
        bool denied = false;
        e = ENOENT;
        for (size_t n; e != 0; at += n + 1) {
            char full[PATH_MAX];
            n = strcspn(at, ":");
            int k = snprintf(full, sizeof full, "%.*s/%s", n > 0 ? (int)n : 1, n > 0 ? at : ".",
                             args[0]);
            e = k < (int)sizeof full ? posix_spawnp(pid, full, &f, &a, args, env) : ENAMETOOLONG;
            denied = denied || e == EACCES;
            bool goes_on = e == ENOENT || e == ENOTDIR || e == EACCES || e == ENAMETOOLONG;
            if (!goes_on || at[n] == '\0') {
                break;
            }
        }
        e = e != 0 && denied ? EACCES : e;
    }
    zx_env_lock(false);
    posix_spawn_file_actions_destroy(&f);
    posix_spawnattr_destroy(&a);
    return e;
}
#endif

typedef struct start {
    int8_t **args, **env, *dir;
    int32_t *how, *ends, r;
} start;

static int32_t spawn_now(int8_t **args, int8_t **env, int8_t *dir, int32_t *how, int32_t *ends) {
    int pipes[3][2] = {{-1, -1}, {-1, -1}, {-1, -1}};
    int tell[2] = {-1, -1};
#if defined(__APPLE__)
    int e = 0;
#else
    int e = pipe_of(tell);
#endif
    for (int i = 0; i < 3 && e == 0; i++) {
        e = how[i] == IO_PIPE ? pipe_of(pipes[i]) : 0;
    }
    pid_t pid = -1;
    if (e == 0) {
        /* Whoever started us may have had `SIGCHLD` ignored. Then the system would forget a
         * program as soon as it ends: nobody could ask for its exit code, and its number
         * could belong to another one before `kill`. */
        struct sigaction chld;
        if (sigaction(SIGCHLD, NULL, &chld) == 0 &&
            (chld.sa_handler == SIG_IGN || (chld.sa_flags & SA_NOCLDWAIT) != 0)) {
            signal(SIGCHLD, SIG_DFL);
        }
        /* What was printed earlier comes out first. */
        zx_out_flush();
#if defined(__APPLE__)
        e = start_named((char **)args, (char **)env, (const char *)dir, how, pipes, &pid);
    }
#else
        /* What the new process receives before it becomes another program isn't for us. */
        sigset_t all, old;
        sigfillset(&all);
        pthread_sigmask(SIG_SETMASK, &all, &old);
        /* Nobody changes the environment meanwhile: the copy that the child gets, and searches
         * for `PATH`, is complete. The child leaves the lock alone. */
        zx_env_lock(true);
        pid = fork();
        if (pid == 0) {
            become((char **)args, (char **)env, (const char *)dir, how, pipes, tell[1]);
        }
        e = pid < 0 ? zx_errno() : 0;
        zx_env_lock(false);
        pthread_sigmask(SIG_SETMASK, &old, NULL);
    }
    if (e == 0) {
        close(tell[1]);
        tell[1] = -1;
        ssize_t k;
        AGAIN(k, read(tell[0], &e, sizeof e));
        if (k == (ssize_t)sizeof e) {
            int r;
            AGAIN(r, waitpid(pid, NULL, 0));
        } else {
            e = 0;
        }
    }
#endif
    close_both(tell);
    for (int i = 0; i < 3; i++) {
        int ours = i == 0 ? 1 : 0;
        ends[i] = -1;
        if (e == 0) {
            int f = pipes[i][ours];
            if (f >= 0) {
                /* Ours alone: to the system the other end is a different one. */
                fcntl(f, F_SETFL, fcntl(f, F_GETFL) | O_NONBLOCK);
                zx_forget(f);
            }
            ends[i] = f;
            pipes[i][ours] = -1;
        }
        close_both(pipes[i]);
    }
    return e != 0 ? -e : (int32_t)pid;
}

static void start_now(void *arg) {
    start *s = arg;
    s->r = spawn_now(s->args, s->env, s->dir, s->how, s->ends);
}

/* Starts a program. `ends` gets our ends of the pipes, or -1. */
int32_t zx_os_spawn(int8_t **args, int8_t **env, int8_t *dir, int32_t *how, int32_t *ends) {
    start s = {args, env, dir, how, ends, 0};
    zx_away(start_now, &s);
    return s.r;
}

/* The exit code, or 128 plus the number of the signal that ended it. With `now` it
 * doesn't wait: -1 if the program is still running. */
int64_t zx_os_wait(int32_t pid, bool now) {
    int s;
    pid_t r;
    for (int64_t ns = FIRST_PAUSE;; ns = longer(ns)) {
        AGAIN(r, waitpid(pid, &s, WNOHANG));
        if (r != 0 || now) {
            break;
        }
        if (!zx_pause(ns)) {
            AGAIN(r, waitpid(pid, &s, 0));
            break;
        }
    }
    if (r < 0) {
        return -1 - (int64_t)zx_errno();
    }
    if (r == 0) {
        return -1;
    }
    return WIFSIGNALED(s) ? 128 + WTERMSIG(s) : WEXITSTATUS(s);
}

int32_t zx_os_kill(int32_t pid) {
    return kill(pid, SIGKILL) != 0 ? -zx_errno() : 0;
}

int32_t zx_os_pid(void) {
    return (int32_t)getpid();
}

/* See zex_ctx.h. */
void zx_call_at_exit(void);
void zx_test_quits(int32_t code);

_Noreturn void zx_os_exit(int32_t code) {
    zx_test_quits(code);
    zx_call_at_exit();
    _exit(zx_out_end(code));
}

/* Waits until one of two pipes (negative: none) can be read: 1, 2 or 3. */
int32_t zx_os_ready(int32_t a, int32_t b) {
    for (;;) {
        int32_t fds[2];
        uint32_t seen[2];
        int n = 0;
        for (int i = 0; i < 2; i++) {
            int32_t f = i == 0 ? a : b;
            if (f >= 0) {
                seen[n] = zx_look(f, ZX_IN);
                fds[n++] = f;
            }
        }
        struct pollfd p[2] = {{.fd = a, .events = POLLIN}, {.fd = b, .events = POLLIN}};
        int r;
        AGAIN(r, poll(p, 2, 0));
        if (r != 0) {
            return r < 0 ? -zx_errno() : (p[0].revents != 0) | (p[1].revents != 0) << 1;
        }
        r = zx_ready_any(fds, seen, n, ZX_IN, INT64_MAX);
        if (r == ZX_LEAVES) {
            zx_leave_now();
        } else if (r < 0) {
            return r;
        }
    }
}

/* Writes to a pipe. One that nobody reads is an error: `SIGPIPE` is ignored. */
ptrdiff_t zx_os_write_pipe(int32_t file, uint8_t *from, size_t n) {
    for (;;) {
        uint32_t seen = zx_look(file, ZX_OUT);
        ssize_t k;
        AGAIN(k, write(file, from, n < (size_t)1 << 30 ? n : (size_t)1 << 30));
        if (k >= 0 || zx_errno() != EAGAIN) {
            return k < 0 ? -zx_errno() : k;
        }
        int32_t r = zx_ready(file, ZX_OUT, seen, INT64_MAX);
        if (r == ZX_LEAVES) {
            zx_leave_now();
        } else if (r < 0) {
            return r;
        }
    }
}

/* `setenv`, for whoever holds `zx_env_lock`. With ZEX_RT_CHAOS the list is now and then a
 * different one for a moment, as it is inside `setenv` when it grows: whoever reads it
 * without the lock, or starts a program then, has the wrong variables, and a test sees it. */
int32_t zx_os_set_env(const int8_t *name, const int8_t *value, int32_t over) {
    static uint64_t dice;
    const char *seed = getenv("ZEX_RT_CHAOS");
    /* Any number but 0 will do, also the largest for one that is too large. */
    if (seed != NULL && zx_decimal(seed) != 0) {
        dice = (dice + (uint64_t)zx_decimal(seed)) * 0x9E3779B97F4A7C15ULL + 1;
        if (dice >> 62 == 0) {
            static char *none[] = {"ZEX_LIST_CHANGES=1", NULL};
            char **all = environ;
            environ = none;
            nanosleep(&(struct timespec){.tv_nsec = (long)(dice >> 45 & 0x1FFFF)}, NULL);
            environ = all;
        }
    }
    return setenv((const char *)name, (const char *)value, over);
}

int8_t **zx_os_environ(void) {
    return (int8_t **)environ;
}

/* Both return the length of what they write into `n` bytes at `to`. */
static ptrdiff_t give_text(const char *s, uint8_t *to, size_t n) {
    size_t k = strlen(s);
    if (k > n) {
        return -ENAMETOOLONG;
    }
    memcpy(to, s, k);
    return (ptrdiff_t)k;
}

ptrdiff_t zx_os_home(uint8_t *to, size_t n) {
    char space[4096];
    struct passwd p, *found = NULL;
    int e = getpwuid_r(getuid(), &p, space, sizeof space, &found);
    return e != 0 ? -e : found == NULL || p.pw_dir == NULL ? 0 : give_text(p.pw_dir, to, n);
}

ptrdiff_t zx_os_exe(uint8_t *to, size_t n) {
#if defined(__APPLE__)
    char asked[PATH_MAX], real[PATH_MAX];
    uint32_t room = sizeof asked;
    if (_NSGetExecutablePath(asked, &room) != 0) {
        return -ENAMETOOLONG;
    }
    return realpath(asked, real) == NULL ? -zx_errno() : give_text(real, to, n);
#else
    ssize_t k = readlink("/proc/self/exe", (char *)to, n);
    return k < 0 ? -zx_errno() : (size_t)k == n ? -ENAMETOOLONG : k;
#endif
}
