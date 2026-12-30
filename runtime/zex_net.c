/* Sockets (spec §37.5). `lib/std/net.zex` has operations, each with the time it may
 * take in nanoseconds (negative: no limit); an error is returned as a negative
 * `errno`, or as `NO_HOST` minus an `EAI_` number. All sockets are non-blocking: an
 * operation is tried first, and if it can't continue it waits with `zx_ready`. A
 * task that has to leave does so from here, through `zx_leave_now`, once nothing is
 * open any more (`LEAVES` in zex_zir/src/ir.rs). */
#if defined(__APPLE__)
#define _DARWIN_C_SOURCE
#else
#define _GNU_SOURCE
#endif

#include "zex_rt.h"

#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <stdio.h>
#include <string.h>
#include <sys/file.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#define NO_HOST (-100000)
/* `zx_io_listen`: these minus an `errno` say more than the `errno` alone: the directory of the
 * address couldn't be locked; another program kept it locked the whole time; or the file there
 * seems to belong to a program that is gone, but stays, as its file system has no locks. */
#define NOT_LOCKED (-1000)
#define KEPT_LOCKED (-2000)
#define LEFT_THERE (-3000)

/* The deadline of something that may take `ns` from now on. */
static int64_t end_of(int64_t ns) {
    int64_t end;
    return ns < 0 || __builtin_add_overflow(zx_steady_ns(), ns, &end) ? INT64_MAX : end;
}

static bool not_yet(void) { return zx_errno() == EAGAIN || zx_errno() == EWOULDBLOCK; }

/* C code of the program may have closed the file that had the number before. */
static int fresh(int fd) {
    zx_forget(fd);
    return fd;
}

static void shut(int fd) {
    zx_forget(fd);
    close(fd);
}

#if !defined(__linux__)
/* Closed when another program starts, and never blocking; Linux is told at once. */
static int ours(int fd) {
    int f = fcntl(fd, F_GETFL);
    if (f < 0 || fcntl(fd, F_SETFL, f | O_NONBLOCK) < 0 || fcntl(fd, F_SETFD, FD_CLOEXEC) < 0) {
        int e = zx_errno();
        close(fd);
        return -e;
    }
    return fd;
}
#endif

static int new_socket(int family) {
#if defined(__linux__)
    int fd = socket(family, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
    return fd < 0 ? -zx_errno() : fresh(fd);
#else
    int fd = socket(family, SOCK_STREAM, 0);
    return fd < 0 ? -zx_errno() : ours(fresh(fd));
#endif
}

/* Small pieces are sent at once: `BufWriter` is there for those who write many. */
static void no_delay(int fd) {
    int on = 1;
    setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &on, sizeof on);
}

/* `fd` is connected. After a short read from TCP the next read may wait right away
 * (`zx_dried`). Not so for a Unix socket: there a read stops at a message with
 * files in it, with more to read. */
static void connection(int fd, int family) {
    zx_conn(fd, family == AF_INET || family == AF_INET6);
}

static int unix_name(const char *path, struct sockaddr_un *to) {
    memset(to, 0, sizeof *to);
    to->sun_family = AF_UNIX;
    size_t n = strlen(path);
    if (n == 0) {
        return -EINVAL;
    }
    if (n >= sizeof to->sun_path) {
        return -ENAMETOOLONG;
    }
    memcpy(to->sun_path, path, n + 1);
    return 0;
}

typedef struct question {
    const char *host, *service;
    struct addrinfo want, **list;
    int r, e;
} question;

static void ask(void *arg) {
    question *q = arg;
    q->r = getaddrinfo(q->host, q->service, &q->want, q->list);
    q->e = zx_errno();
}

static int find_host(const char *host, int port, bool to_listen, struct addrinfo **list) {
    char service[16];
    snprintf(service, sizeof service, "%d", port);
    question q = {.host = host[0] == '\0' ? NULL : host, .service = service, .list = list};
    q.want = (struct addrinfo){.ai_family = AF_UNSPEC, .ai_socktype = SOCK_STREAM};
    q.want.ai_flags = AI_NUMERICSERV | (to_listen ? AI_PASSIVE : 0);
    /* Most addresses are numbers, and nobody has to be asked about those. */
    q.want.ai_flags |= AI_NUMERICHOST;
    ask(&q);
    if (q.r == EAI_NONAME && q.host != NULL) {
        q.want.ai_flags &= ~AI_NUMERICHOST;
        zx_away(ask, &q);
    }
    if (q.r == 0) {
        return 0;
    }
    if (q.r == EAI_SYSTEM) {
        return -q.e;
    }
    return NO_HOST - (q.r < 0 ? -q.r : q.r);
}

/* The addresses of a host, for `zx_io_next_ip` and then `zx_io_free_ips`. */
typedef struct ips {
    struct addrinfo *all, *next;
} ips;

void *zx_io_resolve(int8_t *name, int32_t *e) {
    ips *l = calloc(1, sizeof *l);
    if (l == NULL) {
        *e = -ENOMEM;
        return NULL;
    }
    *e = find_host((const char *)name, 0, false, &l->all);
    if (*e < 0) {
        free(l);
        return NULL;
    }
    l->next = l->all;
    return l;
}

/* Returns the length of the next one as a string; -1: there is none. */
int64_t zx_io_next_ip(void *list, uint8_t *to, size_t n) {
    ips *l = list;
    for (; l->next != NULL; l->next = l->next->ai_next) {
        if (getnameinfo(l->next->ai_addr, l->next->ai_addrlen, (char *)to, (socklen_t)n, NULL, 0,
                        NI_NUMERICHOST) == 0) {
            l->next = l->next->ai_next;
            return (int64_t)strlen((char *)to);
        }
    }
    return -1;
}

void zx_io_free_ips(void *list) {
    freeaddrinfo(((ips *)list)->all);
    free(list);
}

/* Binds `fd` to the address and listens there. Returns 0 or the error; `fd` stays open. */
static int take_address(int fd, const struct sockaddr *at, socklen_t n) {
    return bind(fd, at, n) < 0 || listen(fd, SOMAXCONN) < 0 ? -zx_errno() : 0;
}

static int listen_at(int family, const struct sockaddr *at, socklen_t n) {
    int fd = new_socket(family);
    if (fd < 0) {
        return fd;
    }
    int on = 1, off = 0;
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &on, sizeof on);
    if (family == AF_INET6) {
        /* `[::]` accepts IPv4 too, whatever the system's setting is. */
        setsockopt(fd, IPPROTO_IPV6, IPV6_V6ONLY, &off, sizeof off);
    }
    int r = take_address(fd, at, n);
    if (r < 0) {
        close(fd);
        return r;
    }
    return fd;
}

/* A task that has to leave does so in here, so nothing may be open. */
static void rest_for(int64_t ns) {
    if (!zx_pause(ns)) {
        struct timespec t = {.tv_sec = 0, .tv_nsec = (long)ns};
        while (nanosleep(&t, &t) < 0 && zx_errno() == EINTR) {
        }
    }
}

/* For retrying when nothing tells us that it is worth it: a little later each time,
 * up to 25 ms, and not beyond `end`; false: `end` has passed. */
static bool waits_more(int64_t *pause, int64_t end) {
    int64_t left = end - zx_steady_ns();
    if (left <= 0) {
        return false;
    }
    *pause = *pause == 0 ? 200000 : *pause < 25000000 ? *pause * 2 : *pause;
    rest_for(*pause < left ? *pause : left);
    return true;
}

/* Which file it is, whatever its name. */
typedef struct file_id {
    dev_t dev;
    ino_t ino;
} file_id;

static bool same_file(file_id a, file_id b) { return a.dev == b.dev && a.ino == b.ino; }

/* What `lock_folder` returns instead of a file, besides an error (`-errno`): the file
 * system has no locks, or somebody else holds the lock now. */
#define NO_LOCKS (-3000)
#define IS_LOCKED (-3001)

static const char *name_in_folder(const struct sockaddr_un *at) {
    const char *slash = strrchr(at->sun_path, '/');
    return slash == NULL ? at->sun_path : slash + 1;
}

/* What the file of `at` is now, itself and not where a link leads: in `folder` if that
 * is locked, otherwise wherever its path leads. */
static bool look_at(const struct sockaddr_un *at, int folder, struct stat *st) {
    return folder < 0 ? lstat(at->sun_path, st) == 0
                      : fstatat(folder, name_in_folder(at), st, AT_SYMLINK_NOFOLLOW) == 0;
}

/* The socket of a program that is gone stays as a file. True: `at` is one, namely `which`.
 *
 * The probe is a datagram socket. The system first looks whether a socket is open
 * behind the file, then at its kind:
 * - EPROTOTYPE: a stream socket is alive there, including one with a full queue, and one
 *   that is bound and doesn't listen yet;
 * - ECONNREFUSED: none is, the file is dead.
 * Measured on macOS (Darwin 25.6) and Linux 6.8 (arm64), and on no other system. A
 * socket of the same kind wouldn't do: macOS also says ECONNREFUSED when a server's
 * queue is full, and both systems do so before the server has called `listen`;
 * besides, it would stand in that queue as a client. */
static bool left_over(const struct sockaddr_un *at, int folder, file_id *which) {
#if defined(__linux__)
    int fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
#else
    int fd = socket(AF_UNIX, SOCK_DGRAM, 0);
    fd = fd < 0 ? fd : ours(fd);
#endif
    if (fd < 0) {
        return false;
    }
    int r = connect(fd, (const struct sockaddr *)at, sizeof *at);
    bool gone = r < 0 && zx_errno() == ECONNREFUSED;
    close(fd);
    /* Linux says the same about a file that isn't a socket. */
    struct stat st;
    if (!gone || !look_at(at, folder, &st) || !S_ISSOCK(st.st_mode)) {
        return false;
    }
    *which = (file_id){st.st_dev, st.st_ino};
    return true;
}

/* How long a server waits for others that are looking at the same directory. */
#define TURN_TAKES ((int64_t)1000000000)

/* A file only counts as dead if it is so twice, this long apart (`listen_at_path`). */
#define DEAD_FOR ((int64_t)5000000)

/* Closing it wouldn't do: a copy of this process that C code made meanwhile (`fork`)
 * has the same lock, and would keep it for as long as it lives. */
static void free_folder(int folder) {
    if (folder >= 0) {
        flock(folder, LOCK_UN);
        close(folder);
    }
}

/* The directory of `at`, locked until `free_folder`. Doesn't wait. */
static int lock_folder(const struct sockaddr_un *at) {
    char dir[sizeof at->sun_path];
    memcpy(dir, at->sun_path, sizeof dir);
    char *slash = strrchr(dir, '/');
    if (slash == NULL) {
        memcpy(dir, ".", 2);
    } else {
        slash[slash == dir] = '\0';
    }
    int fd, r;
    do {
        fd = open(dir, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    } while (fd < 0 && zx_errno() == EINTR);
    if (fd < 0) {
        return -zx_errno();
    }
    do {
        r = flock(fd, LOCK_EX | LOCK_NB);
    } while (r < 0 && zx_errno() == EINTR);
    if (r < 0) {
        int e = zx_errno();
        close(fd);
        bool none = e == ENOTSUP || e == EOPNOTSUPP || e == ENOSYS || e == EINVAL;
        return e == EWOULDBLOCK ? IS_LOCKED : none ? NO_LOCKS : -e;
    }
    /* By now the path may lead to another directory (a link that was changed, a directory
     * that was recreated), and whoever goes there has the lock of that one: so once more. */
    struct stat locked, there;
    if (fstat(fd, &locked) < 0 || stat(dir, &there) < 0 || locked.st_dev != there.st_dev ||
        locked.st_ino != there.st_ino) {
        free_folder(fd);
        return IS_LOCKED;
    }
    return fd;
}

/* Listens at a path. If something already has the name, takes it over if that is a
 * socket of a program that is gone. Several servers that start at the same time take
 * turns to bind, look and remove: otherwise the second one would remove the file the
 * first one has just created. The first `bind` has its turn too, even if nothing has
 * the name yet: macOS (Darwin 25.6) shows the file for a moment before it knows the
 * socket behind it, and `left_over` calls it dead (27 times in 8,000 rounds, and
 * each time it was alive 2 ms later).
 * So every `bind` and every removal of a dead file happens under the lock, and a server that
 * can't have it (a directory that can't be read, no descriptor left for one more file, a
 * program that keeps the directory locked) gets an error, even for a free name: if it went on
 * without the lock, one that has it could take it for dead. The one exception is a file system
 * without locks: nobody has one there, so a free name is bound and nothing is ever removed.
 * The lock only works among Zex programs. Because of the others, whoever sees a dead
 * file pauses and asks again, and only removes what is dead both times and is the
 * same file. That makes the window short; it doesn't close it.
 * All of this happens here and not on another thread (`zx_away`): those may all be stuck in
 * calls for files that never end. Each call is short, and between two attempts the waiter
 * pauses with nothing open. `made` receives which file was created, for `zx_io_unname`. */
static int listen_at_path(const struct sockaddr_un *at, int64_t *made) {
    int64_t end = zx_steady_ns() + TURN_TAKES, pause = 0;
    file_id dead = {0}, now = dead;
    bool asked = false;
    for (;;) {
        int folder = lock_folder(at);
        if (folder == IS_LOCKED) {
            if (waits_more(&pause, end)) {
                continue;
            }
            return KEPT_LOCKED - EADDRINUSE;
        }
        if (folder < 0 && folder != NO_LOCKS) {
            /* No such directory: there couldn't be a socket either. */
            return folder == -ENOENT || folder == -ENOTDIR ? folder : NOT_LOCKED + folder;
        }
        int fd = new_socket(AF_UNIX);
        if (fd < 0) {
            free_folder(folder);
            return fd;
        }
        /* A link has the name, wherever it leads. Linux says so itself; macOS (Darwin 25.6)
         * creates the file where a dangling link leads. The link would then go away with the
         * Listener and the file would stay, and the lock would be that of another directory. */
        struct stat st;
        bool link = look_at(at, folder, &st) && S_ISLNK(st.st_mode);
        int r = link ? -EADDRINUSE : take_address(fd, (const struct sockaddr *)at, sizeof *at);
        bool again = false;
        if (r == -EADDRINUSE && left_over(at, folder, &now)) {
            if (!asked || !same_file(dead, now)) {
                again = !asked || zx_steady_ns() < end;
                asked = true;
                dead = now;
            } else if (folder < 0) {
                r = LEFT_THERE - EADDRINUSE;
            } else if (unlinkat(folder, name_in_folder(at), 0) == 0) {
                r = take_address(fd, (const struct sockaddr *)at, sizeof *at);
            }
        }
        if (r == 0 && look_at(at, folder, &st)) {
            made[0] = (int64_t)st.st_dev;
            made[1] = (int64_t)st.st_ino;
        }
        free_folder(folder);
        if (r == 0) {
            return fd;
        }
        close(fd);
        if (again) {
            rest_for(DEAD_FOR);
            continue;
        }
        /* macOS (Darwin 25.6) says so if another one creates the file at the same moment. */
        return r == -EEXIST ? -EADDRINUSE : r;
    }
}

/* `made`: two numbers that identify the file of a server at a path; otherwise unchanged. */
int32_t zx_io_listen(int8_t *name, int32_t port, int64_t *made) {
    const char *host = (const char *)name;
    if (port < 0) {
        struct sockaddr_un at;
        int r = unix_name(host, &at);
        return r < 0 ? r : listen_at_path(&at, made);
    }
    struct addrinfo *list;
    int r = find_host(host, port, true, &list);
    if (r < 0) {
        return r;
    }
    r = -EADDRNOTAVAIL;
    for (struct addrinfo *a = list; a != NULL; a = a->ai_next) {
        r = listen_at(a->ai_family, a->ai_addr, a->ai_addrlen);
        if (r >= 0) {
            break;
        }
    }
    freeaddrinfo(list);
    return r;
}

/* A server at a path ends: its file is removed, if the name still refers to that
 * one. Somebody may have removed it, and another server may have the name now. The
 * lock keeps out others that start between the check and the removal; we don't wait
 * for it, since this is a value being dropped. */
void zx_io_unname(int8_t *name, int64_t dev, int64_t ino) {
    struct sockaddr_un at;
    struct stat st;
    if (unix_name((const char *)name, &at) < 0) {
        return;
    }
    int folder = lock_folder(&at);
    if (look_at(&at, folder, &st) && (int64_t)st.st_dev == dev && (int64_t)st.st_ino == ino) {
        if (folder < 0) {
            unlink(at.sun_path);
        } else {
            unlinkat(folder, name_in_folder(&at), 0);
        }
    }
    free_folder(folder);
}

/* Waits for a `connect` to finish: 0, the error, or ZX_LEAVES. */
static int connected(int fd, uint32_t seen, int64_t end) {
    for (;;) {
        int r = zx_ready(fd, ZX_OUT, seen, end);
        if (r < 0) {
            return r == ZX_LEAVES ? r : -r;
        }
        seen = zx_look(fd, ZX_OUT);
        int e;
        socklen_t size = sizeof e;
        if (getsockopt(fd, SOL_SOCKET, SO_ERROR, &e, &size) < 0) {
            return zx_errno();
        }
        /* Linux reports "ready" once for a socket that hasn't started to connect. */
        struct sockaddr_storage peer;
        size = sizeof peer;
        if (e != 0 || getpeername(fd, (struct sockaddr *)&peer, &size) == 0 || zx_errno() != ENOTCONN) {
            return e;
        }
    }
}

static int connect_to(int family, const struct sockaddr *at, socklen_t n, int64_t end) {
    int fd = new_socket(family);
    if (fd < 0) {
        return fd;
    }
    int e = 0;
    uint32_t seen = zx_look(fd, ZX_OUT);
    if (connect(fd, at, n) < 0) {
        e = zx_errno();
        if (e == EINPROGRESS || e == EINTR) {
            e = connected(fd, seen, end);
        }
    }
    if (e != 0) {
        shut(fd);
        return e == ZX_LEAVES ? e : -e;
    }
    if (family != AF_UNIX) {
        no_delay(fd);
    }
    connection(fd, family);
    return fd;
}

/* An address that never answers must leave time for the next ones: each gets an equal share
 * of what is left, but no less than this, during which the first packet can be lost once. */
#define ADDRESS_TAKES ((int64_t)2000000000)

/* When the next of `n` addresses has to be done. */
static int64_t part_of(int64_t end, int n) {
    int64_t now = zx_steady_ns();
    if (n < 2 || end == INT64_MAX || end <= now) {
        return end;
    }
    int64_t part = (end - now) / n;
    part = part < ADDRESS_TAKES ? ADDRESS_TAKES : part;
    return part < end - now ? now + part : end;
}

static int connect_host(const char *host, int32_t port, int64_t end) {
    if (port < 0) {
        struct sockaddr_un at;
        int r = unix_name(host, &at);
        return r < 0 ? r : connect_to(AF_UNIX, (struct sockaddr *)&at, sizeof at, end);
    }
    struct addrinfo *list;
    int r = find_host(host, port, false, &list);
    if (r < 0) {
        return r;
    }
    r = -EADDRNOTAVAIL;
    int n = 0;
    for (struct addrinfo *a = list; a != NULL; a = a->ai_next) {
        n += 1;
    }
    for (struct addrinfo *a = list; a != NULL; a = a->ai_next, n--) {
        r = connect_to(a->ai_family, a->ai_addr, a->ai_addrlen, part_of(end, n));
        if (r >= 0 || r == ZX_LEAVES || (r == -ETIMEDOUT && zx_steady_ns() >= end)) {
            break;
        }
    }
    freeaddrinfo(list);
    return r;
}

int32_t zx_io_connect(int8_t *name, int32_t port, int64_t ns) {
    int64_t end = end_of(ns), pause = 0;
    for (;;) {
        zx_io_turn();
        int r = connect_host((const char *)name, port, end);
        /* More want to connect to a Unix socket than may wait there. That is what Linux
         * says; macOS says ECONNREFUSED, as when nobody is listening there. For TCP it
         * means there is no free port. */
        if (r == -EAGAIN && port < 0) {
            if (waits_more(&pause, end)) {
                continue;
            }
            return -ETIMEDOUT;
        }
        if (r != ZX_LEAVES) {
            return r;
        }
        zx_leave_now();
    }
}

/* The waiter holds nothing here, so it may leave at once. */
static int wait_for(int fd, int what, uint32_t seen, int64_t end) {
    int r = zx_ready(fd, what, seen, end);
    if (r == ZX_LEAVES) {
        zx_leave_now();
        return 0;
    }
    return r;
}

int32_t zx_io_accept(int32_t fd, int64_t ns) {
    int64_t end = end_of(ns);
    zx_io_turn();
    for (;;) {
        uint32_t seen = zx_look(fd, ZX_IN);
        /* Where it comes from, to know its family. */
        struct sockaddr_storage from;
        socklen_t size = sizeof from;
        memset(&from, 0, sizeof from);
#if defined(__linux__)
        int c = accept4(fd, (struct sockaddr *)&from, &size, SOCK_NONBLOCK | SOCK_CLOEXEC);
#else
        int c = accept(fd, (struct sockaddr *)&from, &size);
#endif
        if (c >= 0) {
            fresh(c);
#if !defined(__linux__)
            c = ours(c);
            if (c < 0) {
                return c;
            }
#endif
            no_delay(c);
            connection(c, from.ss_family);
            return c;
        }
        if (not_yet()) {
            int r = wait_for(fd, ZX_IN | ZX_FIRST, seen, end);
            if (r < 0) {
                return r;
            }
        } else if (zx_errno() != EINTR && zx_errno() != ECONNABORTED && zx_errno() != EPROTO) {
            /* The others are about one connection that went away before it was accepted. */
            return -zx_errno();
        }
    }
}

int64_t zx_io_read(int32_t fd, uint8_t *to, size_t n, int64_t ns) {
    int64_t end = -2;
    zx_io_turn();
    if (n == 0) {
        /* Nothing to wait for. A `recv` of zero bytes gives EAGAIN on Linux if nothing is there. */
        return 0;
    }
    for (bool first = true;; first = false) {
        uint32_t seen = zx_look(fd, ZX_IN);
        /* The last read emptied the connection and nothing has come since: wait right away.
         * Only before the first attempt; after a wait it always tries. */
        bool skip = first && zx_dry(fd, seen);
        ssize_t r = skip ? -1 : recv(fd, to, n, 0);
        if (r >= 0) {
            if (r > 0 && (size_t)r < n) {
                zx_dried(fd, seen);
            }
            return r;
        }
        if (skip || not_yet()) {
            end = end == -2 ? end_of(ns) : end;
            int w = wait_for(fd, ZX_IN, seen, end);
            if (w < 0) {
                return w;
            }
        } else if (zx_errno() != EINTR) {
            return -zx_errno();
        }
    }
}

/* The system is out of memory for sockets, which passes: macOS says so when others
 * have a lot in flight. No file reports when it is over, so a write keeps trying
 * until its time is up, or for this long if it has no limit. In a program without
 * tasks it is an error at once. */
#define SHORT_OF_MEMORY ((int64_t)30000000000)

static bool rests_for_memory(int64_t *pause, int64_t end) {
    int e = zx_errno();
    int64_t left = end - zx_steady_ns();
    if ((e != ENOBUFS && e != ENOMEM) || left <= 0) {
        return false;
    }
    *pause = *pause == 0 ? 200000 : *pause < 25000000 ? *pause * 2 : *pause;
    bool did = zx_pause(*pause < left ? *pause : left);
    zx_set_errno(e);
    return did;
}

int64_t zx_io_write(int32_t fd, uint8_t *from, size_t n, int64_t ns) {
    int64_t end = -2, memory_end = -2, pause = 0;
    zx_io_turn();
    for (;;) {
        uint32_t seen = zx_look(fd, ZX_OUT);
        ssize_t r = send(fd, from, n, 0);
        if (r >= 0) {
            return r;
        }
        if (not_yet()) {
            end = end == -2 ? end_of(ns) : end;
            int w = wait_for(fd, ZX_OUT, seen, end);
            if (w < 0) {
                return w;
            }
        } else if (zx_errno() != EINTR) {
            int e = zx_errno();
            if (memory_end == -2) {
                memory_end = end_of(ns >= 0 ? ns : SHORT_OF_MEMORY);
            }
            zx_set_errno(e);
            if (!rests_for_memory(&pause, end >= 0 && end < memory_end ? end : memory_end)) {
                return -zx_errno();
            }
        }
    }
}

/* The number is free again whatever the result: never close it twice (close(2)). */
int32_t zx_io_close(int32_t fd) {
    zx_forget(fd);
    return close(fd) < 0 && zx_errno() != EINTR ? -zx_errno() : 0;
}

/* Where a socket is, or who is at the other end, in the form `zx_io_connect` takes.
 * Returns the length. */
int64_t zx_io_name(int32_t fd, bool peer, uint8_t *to, size_t n) {
    struct sockaddr_storage at;
    socklen_t size = sizeof at;
    memset(&at, 0, sizeof at);
    int r = peer ? getpeername(fd, (struct sockaddr *)&at, &size)
                 : getsockname(fd, (struct sockaddr *)&at, &size);
    if (r < 0) {
        return -zx_errno();
    }
    char ip[INET6_ADDRSTRLEN] = "";
    int k = 0;
    if (at.ss_family == AF_INET) {
        const struct sockaddr_in *a = (const struct sockaddr_in *)&at;
        inet_ntop(AF_INET, &a->sin_addr, ip, sizeof ip);
        k = snprintf((char *)to, n, "%s:%d", ip, ntohs(a->sin_port));
    } else if (at.ss_family == AF_INET6) {
        const struct sockaddr_in6 *a = (const struct sockaddr_in6 *)&at;
        inet_ntop(AF_INET6, &a->sin6_addr, ip, sizeof ip);
        k = snprintf((char *)to, n, "[%s]:%d", ip, ntohs(a->sin6_port));
    } else {
        /* A client of a Unix socket has no name of its own. */
        const struct sockaddr_un *a = (const struct sockaddr_un *)&at;
        size_t head = offsetof(struct sockaddr_un, sun_path);
        int len = size > head ? (int)strnlen(a->sun_path, size - head) : 0;
        k = snprintf((char *)to, n, "unix:%.*s", len, a->sun_path);
    }
    return k < 0 ? 0 : (size_t)k < n ? k : (int64_t)n - 1;
}

/* What an error of `find_host` means. */
int64_t zx_io_no_host(int32_t e, uint8_t *to, size_t n) {
    int code = NO_HOST - e;
#if defined(__linux__)
    code = -code;
#endif
    int k = snprintf((char *)to, n, "%s", gai_strerror(code));
    return k < 0 ? 0 : (size_t)k < n ? k : (int64_t)n - 1;
}
