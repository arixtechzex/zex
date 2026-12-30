/* Puts servers at one `unix:` address into the order in which `net.listen` can go wrong. This
 * program has an `unlinkat`, a `bind`, a `connect` and a `flock` of its own, so the runtime in it
 * calls these; they pass everything on to the system but for this:
 *
 * ORDER_GAP: who removes the file of a dead server rests up to that many ms before it goes on,
 * or until the file is there again: another server got into the gap.
 * ORDER_MOMENT: from the start of that gap each `bind` lasts that many ms longer. Inside of `bind` there is a
 * moment when the file is there and its socket is not yet, and the system says of it that it is
 * dead (measured). Here that moment is as long as one likes. Between `bind` and `listen` the
 * system does not say so: a stop there would show nothing.
 * ORDER_NO_LOCKS: the file system has no locks. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE 1
#endif
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

static int gaps, moment, inside;

static long long now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (long long)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static int from_env(const char *name) {
    const char *s = getenv(name);
    return s == NULL ? 0 : atoi(s);
}

/* What the system has under that name. */
static void next(const char *name, void *to, size_t n) {
    void *f = dlsym(RTLD_NEXT, name);
    if (f == NULL) {
        fputs("order.c: the system has no such function\n", stderr);
        _exit(99);
    }
    memcpy(to, &f, n);
}

int unlinkat(int dir, const char *path, int flags) {
    int (*real)(int, const char *, int);
    next("unlinkat", &real, sizeof real);
    struct stat st;
    int is_socket = fstatat(dir, path, &st, AT_SYMLINK_NOFOLLOW) == 0 && S_ISSOCK(st.st_mode);
    int r = real(dir, path, flags);
    int ms = from_env("ORDER_GAP");
    if (r == 0 && is_socket && ms > 0 && __atomic_exchange_n(&gaps, 1, __ATOMIC_SEQ_CST) == 0) {
        __atomic_store_n(&moment, from_env("ORDER_MOMENT"), __ATOMIC_SEQ_CST);
        struct timespec one = {.tv_sec = 0, .tv_nsec = 1000000};
        long long end = now_ms() + ms;
        int came = 0;
        while (!came && now_ms() < end) {
            nanosleep(&one, NULL);
            came = fstatat(dir, path, &st, AT_SYMLINK_NOFOLLOW) == 0;
        }
        fprintf(stderr, "gap: %s\n", came ? "somebody came" : "nobody came");
    }
    return r;
}

int unlink(const char *path) { return unlinkat(AT_FDCWD, path, 0); }

int bind(int fd, const struct sockaddr *at, socklen_t n) {
    int (*real)(int, const struct sockaddr *, socklen_t);
    next("bind", &real, sizeof real);
    int ms = at->sa_family == AF_UNIX ? __atomic_load_n(&moment, __ATOMIC_SEQ_CST) : 0;
    if (ms == 0) {
        return real(fd, at, n);
    }
    __atomic_add_fetch(&inside, 1, __ATOMIC_SEQ_CST);
    int r = real(fd, at, n), e = errno;
    if (r == 0) {
        struct timespec t = {.tv_sec = ms / 1000, .tv_nsec = ms % 1000 * 1000000L};
        nanosleep(&t, NULL);
    }
    __atomic_sub_fetch(&inside, 1, __ATOMIC_SEQ_CST);
    errno = e;
    return r;
}

/* The question whether a file is dead is the one `connect` of a datagram socket to a path. */
int connect(int fd, const struct sockaddr *at, socklen_t n) {
    int (*real)(int, const struct sockaddr *, socklen_t);
    next("connect", &real, sizeof real);
    int kind = 0;
    socklen_t size = sizeof kind;
    getsockopt(fd, SOL_SOCKET, SO_TYPE, &kind, &size);
    if (at->sa_family == AF_UNIX && kind == SOCK_DGRAM &&
        __atomic_load_n(&inside, __ATOMIC_SEQ_CST) > 0) {
        fputs("asked inside of bind\n", stderr);
        errno = ECONNREFUSED;
        return -1;
    }
    return real(fd, at, n);
}

int flock(int fd, int how) {
    int (*real)(int, int);
    next("flock", &real, sizeof real);
    if (from_env("ORDER_NO_LOCKS")) {
        errno = ENOTSUP;
        return -1;
    }
    return real(fd, how);
}
