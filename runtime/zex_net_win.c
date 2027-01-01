/* Sockets (spec §37.5): the functions of zex_net.c for Windows. `lib/std/net.zex` has
 * operations, each with the time it may take in nanoseconds (negative: no limit); an error is
 * returned as a negative `errno`, or as `NO_HOST` minus the number that the lookup of a name
 * gave. All sockets are non-blocking: an operation is tried first, and if it can't continue it
 * waits with `zx_ready`. A task that has to leave does so from here, through `zx_leave_now`,
 * once nothing is open any more (`LEAVES` in zex_zir/src/ir.rs).
 *
 * A Unix socket is an error so far (ENOTSUP). */
#define ZX_RUNTIME
#include "zex_win.h"

#include "zex_ctx.h"
#include "zex_rt.h"

#include <mstcpip.h>
#include <mswsock.h>

#define NO_HOST (-100000)

/* The deadline of something that may take `ns` from now on. */
static int64_t end_of(int64_t ns) {
    int64_t end;
    return ns < 0 || __builtin_add_overflow(zx_steady_ns(), ns, &end) ? INT64_MAX : end;
}

/* The `errno` of the call that just failed. */
static int why(void) { return zx_w_errno((DWORD)WSAGetLastError()); }

/* For another number the call that follows fails. */
static SOCKET socket_of(int32_t fd) {
    zx_w_file f;
    return zx_w_get(fd, &f) && f.kind == ZX_W_SOCKET ? (SOCKET)f.h : INVALID_SOCKET;
}

/* The number for `s`, which never blocks from here on. On an error it is closed. */
static int numbered(SOCKET s) {
    u_long on = 1;
    if (ioctlsocket(s, FIONBIO, &on) != 0) {
        int e = why();
        closesocket(s);
        return -e;
    }
    int fd = zx_w_add((HANDLE)s, ZX_W_SOCKET, ZX_W_NONBLOCK);
    if (fd < 0) {
        return -zx_errno();
    }
    zx_forget(fd);
    return fd;
}

static void shut(int fd) {
    zx_forget(fd);
    close(fd);
}

/* Other programs that we start don't get it, nor those accepted from it. */
static int new_socket(int family) {
    if (!zx_w_net()) {
        return -zx_errno();
    }
    SOCKET s = WSASocketW(family, SOCK_STREAM, IPPROTO_TCP, NULL, 0,
                          WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT);
    return s == INVALID_SOCKET ? -why() : numbered(s);
}

static int set(int fd, int level, int name, int value) {
    return setsockopt(socket_of(fd), level, name, (const char *)&value, sizeof value);
}

/* Small pieces are sent at once: `BufWriter` is there for those who write many. */
static void no_delay(int fd) { set(fd, IPPROTO_TCP, TCP_NODELAY, 1); }

typedef struct question {
    const wchar_t *host, *service;
    ADDRINFOW want, **list;
    int r;
} question;

static void ask(void *arg) {
    question *q = arg;
    q->r = GetAddrInfoW(q->host, q->service, &q->want, q->list);
}

static int find_host(const char *host, int port, bool to_listen, ADDRINFOW **list) {
    if (!zx_w_net()) {
        return -zx_errno();
    }
    wchar_t service[16], *name = NULL;
    swprintf(service, sizeof service / sizeof *service, L"%d", port);
    if (host[0] != '\0' && (name = zx_w_wide(host)) == NULL) {
        /* What isn't UTF-8 is no name either. */
        return zx_errno() == ENOMEM ? -ENOMEM : NO_HOST - WSAHOST_NOT_FOUND;
    }
    question q = {.host = name, .service = service, .list = list};
    q.want = (ADDRINFOW){.ai_family = AF_UNSPEC, .ai_socktype = SOCK_STREAM};
    q.want.ai_flags = AI_NUMERICSERV | (to_listen ? AI_PASSIVE : 0);
    /* Most addresses are numbers, and nobody has to be asked about those. */
    q.want.ai_flags |= AI_NUMERICHOST;
    ask(&q);
    if (q.r == WSAHOST_NOT_FOUND && name != NULL) {
        q.want.ai_flags &= ~AI_NUMERICHOST;
        zx_away(ask, &q);
    }
    free(name);
    return q.r == 0 ? 0 : NO_HOST - q.r;
}

/* The addresses of a host, for `zx_io_next_ip` and then `zx_io_free_ips`. */
typedef struct ips {
    ADDRINFOW *all, *next;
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
        if (getnameinfo(l->next->ai_addr, (socklen_t)l->next->ai_addrlen, (char *)to, (DWORD)n,
                        NULL, 0, NI_NUMERICHOST) == 0) {
            l->next = l->next->ai_next;
            return (int64_t)strlen((char *)to);
        }
    }
    return -1;
}

void zx_io_free_ips(void *list) {
    FreeAddrInfoW(((ips *)list)->all);
    free(list);
}

/* How many connections may wait to be accepted, as on Linux. With SOMAXCONN it is 200, and the
 * system refuses the rest. A negative number is what SOMAXCONN_HINT makes of it. */
#define MAY_WAIT (-4096)

static int listen_at(int family, const struct sockaddr *at, int n) {
    int fd = new_socket(family);
    if (fd < 0) {
        return fd;
    }
    /* Here SO_REUSEADDR would let another program take the port while we listen. Without it an
     * address is free again at once, whatever connections are left from before. */
    BOOL only = TRUE;
    if (setsockopt(socket_of(fd), SOL_SOCKET, SO_EXCLUSIVEADDRUSE, (const char *)&only,
                   sizeof only) != 0) {
        /* Better not to listen than to share the port without knowing. */
        int e = why();
        shut(fd);
        return -e;
    }
    if (family == AF_INET6) {
        /* `[::]` accepts IPv4 too; the system's default is that it doesn't. */
        set(fd, IPPROTO_IPV6, IPV6_V6ONLY, 0);
    }
    SOCKET s = socket_of(fd);
    if (bind(s, at, n) != 0 || listen(s, MAY_WAIT) != 0) {
        int e = why();
        shut(fd);
        return -e;
    }
    return fd;
}

/* `made` is for the file of a Unix socket. */
int32_t zx_io_listen(int8_t *name, int32_t port, int64_t *made) {
    (void)made;
    if (port < 0) {
        return -ENOTSUP;
    }
    ADDRINFOW *list;
    int r = find_host((const char *)name, port, true, &list);
    if (r < 0) {
        return r;
    }
    r = -EADDRNOTAVAIL;
    for (ADDRINFOW *a = list; a != NULL; a = a->ai_next) {
        r = listen_at(a->ai_family, a->ai_addr, (int)a->ai_addrlen);
        if (r >= 0) {
            break;
        }
    }
    FreeAddrInfoW(list);
    return r;
}

/* There are no Unix sockets yet, so no file of one. */
void zx_io_unname(int8_t *name, int64_t dev, int64_t ino) {
    (void)name;
    (void)dev;
    (void)ino;
}

/* Waits for a `connect` to finish: 0, the error, or ZX_LEAVES. */
static int connected(int fd, uint32_t seen, int64_t end) {
    SOCKET s = socket_of(fd);
    for (;;) {
        int r = zx_ready(fd, ZX_OUT, seen, end);
        if (r < 0) {
            return r == ZX_LEAVES ? r : -r;
        }
        seen = zx_look(fd, ZX_OUT);
        int e, size = sizeof e;
        if (getsockopt(s, SOL_SOCKET, SO_ERROR, (char *)&e, &size) != 0) {
            return why();
        }
        if (e != 0) {
            return zx_w_errno((DWORD)e);
        }
        /* The seconds since then; all bits: not connected yet. `getpeername` wouldn't do, as it
         * already works while the socket is connecting. */
        DWORD since;
        size = sizeof since;
        if (getsockopt(s, SOL_SOCKET, SO_CONNECT_TIME, (char *)&since, &size) != 0) {
            return why();
        }
        if (since != UINT32_MAX) {
            return 0;
        }
    }
}

static bool is_this_machine(const struct sockaddr *at) {
    if (at->sa_family == AF_INET) {
        const struct sockaddr_in *a = (const struct sockaddr_in *)(const void *)at;
        return ntohl(a->sin_addr.s_addr) >> 24 == 127;
    }
    const struct sockaddr_in6 *a = (const struct sockaddr_in6 *)(const void *)at;
    return at->sa_family == AF_INET6 && IN6_IS_ADDR_LOOPBACK(&a->sin6_addr);
}

/* Windows tries three more times when nobody listens, which takes two seconds. Within this
 * machine no packet is lost, and the first answer is the right one. */
static void ask_once(int fd) {
    TCP_INITIAL_RTO_PARAMETERS p = {TCP_INITIAL_RTO_DEFAULT_RTT,
                                    TCP_INITIAL_RTO_NO_SYN_RETRANSMISSIONS};
    DWORD n;
    WSAIoctl(socket_of(fd), SIO_TCP_INITIAL_RTO, &p, sizeof p, NULL, 0, &n, NULL, NULL);
}

static int connect_to(int family, const struct sockaddr *at, int n, int64_t end) {
    int fd = new_socket(family);
    if (fd < 0) {
        return fd;
    }
    if (is_this_machine(at)) {
        ask_once(fd);
    }
    int e = 0;
    uint32_t seen = zx_look(fd, ZX_OUT);
    if (connect(socket_of(fd), at, n) != 0) {
        /* It says WSAEWOULDBLOCK where others say EINPROGRESS. */
        e = WSAGetLastError() == WSAEWOULDBLOCK ? connected(fd, seen, end) : why();
    }
    if (e != 0) {
        shut(fd);
        /* All ports are taken. Windows calls that an address in use, which sounds like the one
         * the caller asked for. */
        e = e == EADDRINUSE ? EADDRNOTAVAIL : e;
        return e == ZX_LEAVES ? e : -e;
    }
    no_delay(fd);
    zx_conn(fd, true);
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
    ADDRINFOW *list;
    int r = find_host(host, port, false, &list);
    if (r < 0) {
        return r;
    }
    r = -EADDRNOTAVAIL;
    int n = 0;
    for (ADDRINFOW *a = list; a != NULL; a = a->ai_next) {
        n += 1;
    }
    for (ADDRINFOW *a = list; a != NULL; a = a->ai_next, n--) {
        r = connect_to(a->ai_family, a->ai_addr, (int)a->ai_addrlen, part_of(end, n));
        if (r >= 0 || r == ZX_LEAVES || (r == -ETIMEDOUT && zx_steady_ns() >= end)) {
            break;
        }
    }
    FreeAddrInfoW(list);
    return r;
}

int32_t zx_io_connect(int8_t *name, int32_t port, int64_t ns) {
    int64_t end = end_of(ns);
    if (port < 0) {
        return -ENOTSUP;
    }
    for (;;) {
        zx_io_turn();
        int r = connect_host((const char *)name, port, end);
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
        SOCKET s = accept(socket_of(fd), NULL, NULL);
        if (s != INVALID_SOCKET) {
            int c = numbered(s);
            if (c >= 0) {
                no_delay(c);
                zx_conn(c, true);
            }
            return c;
        }
        int e = WSAGetLastError();
        if (e == WSAEWOULDBLOCK) {
            int r = wait_for(fd, ZX_IN | ZX_FIRST, seen, end);
            if (r < 0) {
                return r;
            }
        } else if (e != WSAEINTR && e != WSAECONNABORTED && e != WSAECONNRESET) {
            /* The others are about one connection that went away before it was accepted. */
            return -zx_w_errno((DWORD)e);
        }
    }
}

/* More at once than fits into a number for Winsock. */
#define MOST_READ ((size_t)1 << 30)

int64_t zx_io_read(int32_t fd, uint8_t *to, size_t n, int64_t ns) {
    int64_t end = -2;
    zx_io_turn();
    if (n == 0) {
        /* Nothing to wait for. */
        return 0;
    }
    for (;;) {
        uint32_t seen = zx_look(fd, ZX_IN);
        int r = recv(socket_of(fd), (char *)to, (int)(n < MOST_READ ? n : MOST_READ), 0);
        if (r >= 0) {
            return r;
        }
        int e = WSAGetLastError();
        if (e == WSAEWOULDBLOCK) {
            end = end == -2 ? end_of(ns) : end;
            int w = wait_for(fd, ZX_IN, seen, end);
            if (w < 0) {
                return w;
            }
        } else if (e != WSAEINTR) {
            return -zx_w_errno((DWORD)e);
        }
    }
}

/* The system is out of memory for sockets, which passes. No file reports when it is over, so a
 * write keeps trying until its time is up, or for this long if it has no limit. In a program
 * without tasks it is an error at once. */
#define SHORT_OF_MEMORY ((int64_t)30000000000)

static bool rests_for_memory(int e, int64_t *pause, int64_t end) {
    int64_t left = end - zx_steady_ns();
    if ((e != ENOBUFS && e != ENOMEM) || left <= 0) {
        return false;
    }
    *pause = *pause == 0 ? 200000 : *pause < 25000000 ? *pause * 2 : *pause;
    return zx_pause(*pause < left ? *pause : left);
}

/* Once there is room for one byte Windows takes everything (64 MiB in one call) and keeps it in
 * memory that no other program can use then. */
#define MOST_WRITE ((size_t)256 << 10)

int64_t zx_io_write(int32_t fd, uint8_t *from, size_t n, int64_t ns) {
    int64_t end = -2, memory_end = -2, pause = 0;
    zx_io_turn();
    for (;;) {
        uint32_t seen = zx_look(fd, ZX_OUT);
        int r = send(socket_of(fd), (const char *)from, (int)(n < MOST_WRITE ? n : MOST_WRITE), 0);
        if (r >= 0) {
            return r;
        }
        int e = WSAGetLastError();
        if (e == WSAEWOULDBLOCK) {
            end = end == -2 ? end_of(ns) : end;
            int w = wait_for(fd, ZX_OUT, seen, end);
            if (w < 0) {
                return w;
            }
        } else if (e != WSAEINTR) {
            e = zx_w_errno((DWORD)e);
            if (memory_end == -2) {
                memory_end = end_of(ns >= 0 ? ns : SHORT_OF_MEMORY);
            }
            if (!rests_for_memory(e, &pause, end >= 0 && end < memory_end ? end : memory_end)) {
                return -e;
            }
        }
    }
}

int32_t zx_io_close(int32_t fd) {
    zx_forget(fd);
    return close(fd) < 0 ? -zx_errno() : 0;
}

/* Where a socket is, or who is at the other end, in the form `zx_io_connect` takes.
 * Returns the length. */
int64_t zx_io_name(int32_t fd, bool peer, uint8_t *to, size_t n) {
    struct sockaddr_storage at;
    int size = sizeof at;
    memset(&at, 0, sizeof at);
    int r = peer ? getpeername(socket_of(fd), (struct sockaddr *)&at, &size)
                 : getsockname(socket_of(fd), (struct sockaddr *)&at, &size);
    if (r != 0) {
        return -why();
    }
    char ip[INET6_ADDRSTRLEN] = "";
    int k;
    if (at.ss_family == AF_INET6) {
        const struct sockaddr_in6 *a = (const struct sockaddr_in6 *)&at;
        inet_ntop(AF_INET6, &a->sin6_addr, ip, sizeof ip);
        k = snprintf((char *)to, n, "[%s]:%d", ip, ntohs(a->sin6_port));
    } else {
        const struct sockaddr_in *a = (const struct sockaddr_in *)&at;
        inet_ntop(AF_INET, &a->sin_addr, ip, sizeof ip);
        k = snprintf((char *)to, n, "%s:%d", ip, ntohs(a->sin_port));
    }
    return k < 0 ? 0 : (size_t)k < n ? k : (int64_t)n - 1;
}

/* What an error of `find_host` means, in the words of Linux: those of Windows are in the
 * language of the system. */
int64_t zx_io_no_host(int32_t e, uint8_t *to, size_t n) {
    int code = NO_HOST - e;
    const char *s;
    switch (code) {
    case WSAHOST_NOT_FOUND:
        s = "Name or service not known";
        break;
    case WSATRY_AGAIN:
        s = "Temporary failure in name resolution";
        break;
    case WSANO_RECOVERY:
        s = "Non-recoverable failure in name resolution";
        break;
    case WSANO_DATA:
        s = "No address associated with hostname";
        break;
    case WSAEAFNOSUPPORT:
        s = "ai_family not supported";
        break;
    case WSATYPE_NOT_FOUND:
        s = "Servname not supported for ai_socktype";
        break;
    case WSAESOCKTNOSUPPORT:
        s = "ai_socktype not supported";
        break;
    case WSAEINVAL:
        s = "Bad value for ai_flags";
        break;
    case WSA_NOT_ENOUGH_MEMORY:
        s = "Memory allocation failure";
        break;
    default:
        s = zx_w_text(zx_w_errno((DWORD)code));
        s = s != NULL ? s : "Unknown error";
    }
    int k = snprintf((char *)to, n, "%s", s);
    return k < 0 ? 0 : (size_t)k < n ? k : (int64_t)n - 1;
}
