/* What `std.fs` and `std.proc` need of the operating system. An error is
 * given as the negative `errno`. */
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
#include <pwd.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/stat.h>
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
    } while (r < 0 && errno == EINTR)

/* -------------------------------------------------------------- files */

enum { HOW_READ = 1, HOW_WRITE = 2, HOW_ADD = 4, HOW_MAKE = 8, HOW_CUT = 16, HOW_NEW = 32 };

int32_t zx_os_open(int8_t *path, int32_t how, uint32_t mode) {
    int writes = how & (HOW_WRITE | HOW_ADD);
    int f = how & HOW_READ ? (writes ? O_RDWR : O_RDONLY) : O_WRONLY;
    f |= how & HOW_ADD ? O_APPEND : 0;
    f |= how & HOW_MAKE ? O_CREAT : 0;
    f |= how & HOW_CUT ? O_TRUNC : 0;
    f |= how & HOW_NEW ? O_CREAT | O_EXCL : 0;
    int r;
    AGAIN(r, open((const char *)path, f | O_CLOEXEC, (mode_t)mode));
    return r < 0 ? -errno : r;
}

int64_t zx_os_seek(int32_t file, int64_t to, bool from_here) {
    off_t r = lseek(file, (off_t)to, from_here ? SEEK_CUR : SEEK_SET);
    return r < 0 ? -errno : (int64_t)r;
}

int32_t zx_os_sync(int32_t file) {
    int r;
#if defined(__APPLE__)
    /* `fsync` leaves the bytes in the memory of the disk. */
    AGAIN(r, fcntl(file, F_FULLFSYNC));
    if (r == 0) {
        return 0;
    }
#endif
    AGAIN(r, fsync(file));
    return r < 0 ? -errno : 0;
}

int32_t zx_os_lock(int32_t file, bool on) {
    int r;
    AGAIN(r, flock(file, on ? LOCK_EX : LOCK_UN));
    return r < 0 ? -errno : 0;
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
int32_t zx_os_info(int8_t *path, bool of_link, int64_t *to) {
    struct stat s;
    const char *p = (const char *)path;
    if ((of_link ? lstat(p, &s) : stat(p, &s)) != 0) {
        return -errno;
    }
    put_info(&s, to);
    return 0;
}

int32_t zx_os_file_info(int32_t file, int64_t *to) {
    struct stat s;
    if (fstat(file, &s) != 0) {
        return -errno;
    }
    put_info(&s, to);
    return 0;
}

int32_t zx_os_set_mode(int32_t file, uint32_t mode) {
    return fchmod(file, (mode_t)mode) != 0 ? -errno : 0;
}

int32_t zx_os_real(int8_t *path, uint8_t *to, size_t n) {
    char *r = realpath((const char *)path, NULL);
    if (r == NULL) {
        return -errno;
    }
    size_t k = strlen(r);
    if (k <= n) {
        memcpy(to, r, k);
    }
    free(r);
    return k <= n ? (int32_t)k : -ENAMETOOLONG;
}

int32_t zx_os_make_dir(int8_t *path) {
    return mkdir((const char *)path, 0777) != 0 ? -errno : 0;
}

int32_t zx_os_remove(int8_t *path) {
    const char *p = (const char *)path;
    struct stat s;
    if (lstat(p, &s) != 0 || (S_ISDIR(s.st_mode) ? rmdir(p) : unlink(p)) != 0) {
        return -errno;
    }
    return 0;
}

/* Removes `name` in the directory `at`. Links are removed and not followed:
 * also when somebody puts one there meanwhile. */
static int remove_in(int at, const char *name) {
    int e = unlinkat(at, name, 0) == 0 ? 0 : errno;
    if (e == 0 || (e != EISDIR && e != EPERM)) {
        return e;
    }
    int f = openat(at, name, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    if (f < 0) {
        return errno == ENOTDIR || errno == ELOOP ? e : errno;
    }
    DIR *d = fdopendir(f);
    if (d == NULL) {
        e = errno;
        close(f);
        return e;
    }
    e = 0;
    /* What is removed while a directory is read may hide other names. */
    bool again = true;
    while (e == 0 && again) {
        again = false;
        rewinddir(d);
        struct dirent *x;
        while (e == 0 && (x = readdir(d)) != NULL) {
            if (strcmp(x->d_name, ".") != 0 && strcmp(x->d_name, "..") != 0) {
                e = remove_in(f, x->d_name);
                again = true;
            }
        }
    }
    closedir(d);
    if (e == 0 && unlinkat(at, name, AT_REMOVEDIR) != 0) {
        e = errno;
    }
    return e;
}

int32_t zx_os_remove_all(int8_t *path) {
    int e = remove_in(AT_FDCWD, (const char *)path);
    return e == ENOENT ? 0 : -e;
}

int32_t zx_os_rename(int8_t *from, int8_t *to) {
    return rename((const char *)from, (const char *)to) != 0 ? -errno : 0;
}

/* The directory, or null with the error in `e`. */
void *zx_os_dir_open(int8_t *path, int32_t *e) {
    DIR *d = opendir((const char *)path);
    *e = d == NULL ? -errno : 0;
    return d;
}

/* The next name, which is there until the next call; null at the end. */
uint8_t *zx_os_dir_next(void *dir, int32_t *e, int32_t *kind) {
    for (;;) {
        errno = 0;
        struct dirent *x = readdir(dir);
        *e = -errno;
        if (x == NULL) {
            return NULL;
        }
        if (strcmp(x->d_name, ".") == 0 || strcmp(x->d_name, "..") == 0) {
            continue;
        }
        switch (x->d_type) {
        case DT_REG:
            *kind = 0;
            break;
        case DT_DIR:
            *kind = 1;
            break;
        case DT_LNK:
            *kind = 2;
            break;
        case DT_UNKNOWN: {
            struct stat s;
            int r = fstatat(dirfd(dir), x->d_name, &s, AT_SYMLINK_NOFOLLOW);
            *kind = r != 0 ? 3 : (int32_t)kind_of(s.st_mode);
            break;
        }
        default:
            *kind = 3;
        }
        return (uint8_t *)x->d_name;
    }
}

void zx_os_dir_close(void *dir) {
    closedir(dir);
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

static int pipe_of(int p[2]) {
    if (pipe(p) != 0) {
        return errno;
    }
    fcntl(p[0], F_SETFD, FD_CLOEXEC);
    fcntl(p[1], F_SETFD, FD_CLOEXEC);
    return 0;
}

/* Only what is allowed between `fork` and `exec`. */
static _Noreturn void become(char **args, char **env, const char *dir, const int32_t *how,
                             int pipes[3][2], int tell) {
    int e = 0;
    /* A pipe may have the number of another stream: first out of the way. */
    for (int i = 0; i < 3 && e == 0; i++) {
        if (how[i] == IO_PIPE) {
            int mine = pipes[i][i == 0 ? 0 : 1];
            if (mine < 3) {
                /* Only the copy that `dup2` makes of it is for the program. */
                mine = fcntl(mine, F_DUPFD_CLOEXEC, 3);
                e = mine < 0 ? errno : 0;
            }
            pipes[i][0] = mine;
        }
    }
    for (int i = 0; i < 3 && e == 0; i++) {
        if (how[i] == IO_PIPE) {
            e = dup2(pipes[i][0], i) < 0 ? errno : 0;
        } else if (how[i] == IO_NONE) {
            int f = open("/dev/null", i == 0 ? O_RDONLY : O_WRONLY);
            e = f < 0 || (f != i && dup2(f, i) < 0) ? errno : 0;
            if (f > 2) {
                close(f);
            }
        }
    }
    if (e == 0 && dir != NULL && chdir(dir) != 0) {
        e = errno;
    }
    if (e == 0) {
        /* What is ignored stays so in the new program. */
        signal(SIGPIPE, SIG_DFL);
        sigset_t none;
        sigemptyset(&none);
        sigprocmask(SIG_SETMASK, &none, NULL);
        if (env != NULL) {
            environ = env;
        }
        execvp(args[0], args);
        e = errno;
    }
    ssize_t k = write(tell, &e, sizeof e);
    (void)k;
    _exit(127);
}

/* Starts a program. `ends` gets our ends of the pipes, or -1. */
int32_t zx_os_spawn(int8_t **args, int8_t **env, int8_t *dir, int32_t *how, int32_t *ends) {
    int pipes[3][2] = {{-1, -1}, {-1, -1}, {-1, -1}};
    int tell[2] = {-1, -1};
    int e = pipe_of(tell);
    for (int i = 0; i < 3 && e == 0; i++) {
        e = how[i] == IO_PIPE ? pipe_of(pipes[i]) : 0;
    }
    if (tell[1] >= 0 && tell[1] < 3 && e == 0) {
        int f = fcntl(tell[1], F_DUPFD_CLOEXEC, 3);
        if (f < 0) {
            e = errno;
        } else {
            close(tell[1]);
            tell[1] = f;
        }
    }
    pid_t pid = -1;
    if (e == 0) {
        /* Whoever started us may have had `SIGCHLD` ignored. Then the system
         * would forget a program as soon as it ends: nobody could ask for its
         * exit code, and its number could be another one's before `kill`. */
        struct sigaction chld;
        if (sigaction(SIGCHLD, NULL, &chld) == 0 &&
            (chld.sa_handler == SIG_IGN || (chld.sa_flags & SA_NOCLDWAIT) != 0)) {
            signal(SIGCHLD, SIG_DFL);
        }
        /* What was printed before comes out first. */
        zx_out_flush();
        pid = fork();
        if (pid == 0) {
            become((char **)args, (char **)env, (const char *)dir, how, pipes, tell[1]);
        }
        e = pid < 0 ? errno : 0;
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
    close_both(tell);
    for (int i = 0; i < 3; i++) {
        int ours = i == 0 ? 1 : 0;
        ends[i] = -1;
        if (e == 0) {
            ends[i] = pipes[i][ours];
            pipes[i][ours] = -1;
        }
        close_both(pipes[i]);
    }
    return e != 0 ? -e : (int32_t)pid;
}

/* The exit code, or 128 and the number of the signal that ended it. With
 * `now` it does not wait: -1 when the program still runs. */
int64_t zx_os_wait(int32_t pid, bool now) {
    int s;
    pid_t r;
    AGAIN(r, waitpid(pid, &s, now ? WNOHANG : 0));
    if (r < 0) {
        return -1 - (int64_t)errno;
    }
    if (r == 0) {
        return -1;
    }
    return WIFSIGNALED(s) ? 128 + WTERMSIG(s) : WEXITSTATUS(s);
}

int32_t zx_os_kill(int32_t pid) {
    return kill(pid, SIGKILL) != 0 ? -errno : 0;
}

int32_t zx_os_pid(void) {
    return (int32_t)getpid();
}

_Noreturn void zx_os_exit(int32_t code) {
    code = zx_out_end(code);
    fflush(stderr);
    _exit(code);
}

/* Waits until one of two pipes (below zero: none) can be read: 1, 2 or 3. */
int32_t zx_os_ready(int32_t a, int32_t b) {
    struct pollfd p[2] = {{.fd = a, .events = POLLIN}, {.fd = b, .events = POLLIN}};
    int r;
    AGAIN(r, poll(p, 2, -1));
    return r < 0 ? -errno : (p[0].revents != 0) | (p[1].revents != 0) << 1;
}

/* Writes to a pipe. One that nobody reads is an error: `SIGPIPE` is ignored. */
ptrdiff_t zx_os_write_pipe(int32_t file, uint8_t *from, size_t n) {
    ssize_t k;
    AGAIN(k, write(file, from, n < (size_t)1 << 30 ? n : (size_t)1 << 30));
    return k < 0 ? -errno : k;
}

int8_t **zx_os_environ(void) {
    return (int8_t **)environ;
}

/* Both give the length of what they write into `n` bytes at `to`. */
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
    return realpath(asked, real) == NULL ? -errno : give_text(real, to, n);
#else
    ssize_t k = readlink("/proc/self/exe", (char *)to, n);
    return k < 0 ? -errno : (size_t)k == n ? -ENAMETOOLONG : k;
#endif
}
