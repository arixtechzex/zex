/* Files and sockets that a task waits for, and calls that may block a thread: the functions of
 * zex_poll.c for Windows.
 *
 * Each worker has a poller, in which it also sleeps: a completion port. Windows has no list of
 * files to watch, only requests that report once and are then used up. So a wait asks for its
 * file if nobody has yet, and nothing asks again by itself: as long as data is unread, a new
 * request would report it at once, over and over. A request reports what is there when it
 * starts, not only changes, so nothing that came before it is lost.
 *
 * As in zex_poll.c each file has a number that every report increments. A caller reads it
 * before its attempt and waits only if it is still the same.
 *
 * What can be waited for:
 * - a socket, by asking its driver (`ask_socket`);
 * - to read, a pipe that was opened for overlapped calls and has ZX_W_NONBLOCK;
 * - to "read", any other handle with ZX_W_NONBLOCK, until it is signaled: an event, a process.
 * For everything else the wait fails with EPERM, as it does on Linux for a file, and the caller
 * makes its call on another thread.
 *
 * A thread that isn't a task has no poller: it waits with `poll`.
 *
 * tests/model doesn't cover this file: that every wake arrives is searched there for the pollers
 * of zex_poll.c, and here only tested. Two things differ from what the model has:
 * - a poke is the flag `poke` and one packet, not one step. Whoever finds the flag set sends
 *   nothing and relies on the packet of the one who set it, which may still be on its way;
 * - a worker gets requests that are over, not files that are ready. */
#define ZX_RUNTIME
#include "zex_win.h"

#include "zex_ctx.h"
#include "zex_rt.h"
#include "zex_wait.h"

#include <mswsock.h>
#include <winternl.h>

/* ------------------------------------------------------------ the files */

typedef struct file {
    /* Guards the queues, `asked` and `seen`; those of the queues aren't used. */
    int32_t lock;
    /* How often it became ready to read and to write. */
    uint32_t seen[2];
    /* Those waiting to read and to write. */
    zx_waitq q[2];
    /* The request on its way, or NULL. It is for everything that somebody waits for. There is
     * never a second one: of two requests for one socket the driver answers only the first
     * (Windows 11, build 26200), even if they ask for different things. */
    struct request *asked;
    /* The handle the driver knows the socket by; 0: not asked yet. */
    SOCKET base;
    /* It is a connection (`zx_conn`). */
    bool conn;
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

/* What the driver of the sockets takes and returns. Microsoft doesn't describe it; libuv, mio
 * and wepoll use it the same way. */
#define AFD_POLL 0x00012024
enum {
    AFD_RECEIVE = 0x1,
    AFD_SEND = 0x4,
    AFD_DISCONNECT = 0x8,
    AFD_ABORT = 0x10,
    AFD_LOCAL_CLOSE = 0x20,
    AFD_ACCEPT = 0x80,
    AFD_CONNECT_FAIL = 0x100
};
/* Not for urgent data: a read would leave it there, and every new request would report it. */
static const ULONG asks_for[2] = {
    [ZX_IN] = AFD_RECEIVE | AFD_DISCONNECT | AFD_ABORT | AFD_LOCAL_CLOSE | AFD_ACCEPT |
              AFD_CONNECT_FAIL,
    [ZX_OUT] = AFD_SEND | AFD_ABORT | AFD_LOCAL_CLOSE | AFD_CONNECT_FAIL,
};
typedef struct afd_poll {
    LARGE_INTEGER timeout;
    ULONG count, exclusive;
    HANDLE handle;
    ULONG events;
    NTSTATUS status;
} afd_poll;

/* The packet that a port gets once a handle is signaled (Windows 8). */
typedef NTSTATUS(NTAPI *create_packet)(HANDLE *packet, ACCESS_MASK want, OBJECT_ATTRIBUTES *a);
typedef NTSTATUS(NTAPI *send_packet)(HANDLE packet, HANDLE port, HANDLE when, void *key,
                                     void *overlapped, NTSTATUS status, ULONG_PTR information,
                                     BOOLEAN *already);
typedef NTSTATUS(NTAPI *cancel_packet)(HANDLE packet, BOOLEAN even_if_signaled);
static struct {
    create_packet create;
    send_packet send;
    cancel_packet cancel;
} packets;

static BOOL CALLBACK find_packets(INIT_ONCE *once, void *arg, void **out) {
    (void)once;
    (void)arg;
    (void)out;
    HMODULE m = GetModuleHandleW(L"ntdll.dll");
    if (m != NULL) {
        packets.create = (create_packet)(void *)GetProcAddress(m, "NtCreateWaitCompletionPacket");
        packets.send = (send_packet)(void *)GetProcAddress(m, "NtAssociateWaitCompletionPacket");
        packets.cancel = (cancel_packet)(void *)GetProcAddress(m, "NtCancelWaitCompletionPacket");
    }
    if (packets.send == NULL || packets.cancel == NULL) {
        packets.create = NULL;
    }
    return TRUE;
}

static HANDLE new_packet(void) {
    HANDLE h;
    return packets.create != NULL && packets.create(&h, GENERIC_ALL, NULL) >= 0 ? h : NULL;
}

/* A request, which belongs to the system until its packet comes, whatever happens to the file:
 * the system writes into it. Only then is it freed (`arrived`). */
typedef struct request {
    /* First: the packet has its address. */
    OVERLAPPED o;
    file *of;
    int32_t fd;
    /* A bit each for ZX_IN and ZX_OUT. */
    uint32_t what;
    zx_poller *on;
    /* What the call was made with, to cancel it; NULL: there is only a packet. */
    HANDLE with;
    afd_poll afd;
    /* For what isn't a socket. */
    HANDLE event, packet;
} request;

/* Cancelling searches all requests of a handle (4000 of them: 60 us; 512: 4 us), so a
 * poller has several. */
#define DEVICES 16

/* What `port` of a `zx_poller` points to. */
typedef struct port {
    HANDLE h;
    HANDLE devices[DEVICES];
    /* The timeout of a port is up to 16 ms late, this timer about 0.5 ms. NULL: there is none. */
    HANDLE timer, packet;
    /* The packet of the timer is still to come, at `rings` or later. */
    bool set;
    int64_t rings;
} port;
/* What kind of packet it is. */
enum { FOR_FILE = 0, FOR_POKE, FOR_TIMER };

#define MOST_EVENTS 256

bool zx_poll_open(zx_poller *p) {
    static INIT_ONCE once = INIT_ONCE_STATIC_INIT;
    InitOnceExecuteOnce(&once, find_packets, NULL, NULL);
    port *t = calloc(1, sizeof *t);
    if (t == NULL) {
        return false;
    }
    /* The last number is how many threads may be busy with packets. A thread that computes
     * counts, and another one that takes over its worker must get some all the same. */
    t->h = CreateIoCompletionPort(INVALID_HANDLE_VALUE, NULL, 0, INT32_MAX);
    if (t->h == NULL) {
        free(t);
        return false;
    }
    t->packet = new_packet();
    if (t->packet != NULL) {
        t->timer = CreateWaitableTimerExW(NULL, NULL, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                                          TIMER_ALL_ACCESS);
    }
    p->port = t;
    p->poke = 0;
    return true;
}

/* No file has been waited for here. */
void zx_poll_close(zx_poller *p) {
    port *t = p->port;
    for (int i = 0; i < DEVICES; i += 1) {
        if (t->devices[i] != NULL) {
            CloseHandle(t->devices[i]);
        }
    }
    if (t->packet != NULL) {
        CloseHandle(t->packet);
    }
    if (t->timer != NULL) {
        CloseHandle(t->timer);
    }
    CloseHandle(t->h);
    free(t);
}

/* Whoever finds `poke` set leaves it at that: the worker resets it before it looks at what the
 * caller has changed. */
void zx_poll_poke(zx_poller *p) {
    if (__atomic_exchange_n(&p->poke, 1, __ATOMIC_ACQ_REL) != 0) {
        return;
    }
    /* It only fails while the system has no memory. */
    while (!PostQueuedCompletionStatus(((port *)p->port)->h, 0, FOR_POKE, NULL)) {
        Sleep(1);
    }
}

static void free_request(request *r) {
    if (r->packet != NULL) {
        CloseHandle(r->packet);
    }
    if (r->event != NULL) {
        CloseHandle(r->event);
    }
    free(r);
}

/* Lets the timer ring at `until`, in `ns`. One that rings earlier can stay: then the wait ends
 * early, and the worker comes back. That way a limit that moves with every wait costs nothing. */
static bool set_timer(port *t, int64_t until, int64_t ns) {
    if (t->timer == NULL) {
        return false;
    }
    if (t->set && t->rings <= until) {
        return true;
    }
    LARGE_INTEGER due = {.QuadPart = -((ns - 1) / 100 + 1)};
    if (!SetWaitableTimer(t->timer, &due, 0, NULL, NULL, FALSE)) {
        return false;
    }
    BOOLEAN already;
    /* If its packet is still to come, that one does. It may be in the port by now, for the old
     * time: another wait that ends early. */
    if (!t->set && packets.send(t->packet, t->h, t->timer, (void *)(uintptr_t)FOR_TIMER, NULL, 0, 0,
                                &already) < 0) {
        return false;
    }
    t->set = true;
    t->rings = until;
    return true;
}

/* A handle of the driver whose packets go to `t`. Two threads may be here for the same worker. */
static HANDLE device(port *t, int32_t fd) {
    HANDLE *at = &t->devices[fd % DEVICES], h = __atomic_load_n(at, __ATOMIC_ACQUIRE);
    if (h != NULL) {
        return h;
    }
    static wchar_t name[] = L"\\Device\\Afd\\Zex";
    UNICODE_STRING s = {sizeof name - sizeof *name, sizeof name, name};
    OBJECT_ATTRIBUTES a = {.Length = sizeof a, .ObjectName = &s};
    IO_STATUS_BLOCK io;
    NTSTATUS e = NtCreateFile(&h, SYNCHRONIZE, &a, &io, NULL, 0, FILE_SHARE_READ | FILE_SHARE_WRITE,
                              FILE_OPEN, 0, NULL, 0);
    if (e < 0) {
        SetLastError(RtlNtStatusToDosError(e));
        return NULL;
    }
    if (CreateIoCompletionPort(h, t->h, FOR_FILE, 0) == NULL) {
        DWORD why = GetLastError();
        CloseHandle(h);
        SetLastError(why);
        return NULL;
    }
    SetFileCompletionNotificationModes(h, FILE_SKIP_SET_EVENT_ON_HANDLE);
    HANDLE none = NULL;
    if (!__atomic_compare_exchange_n(at, &none, h, false, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) {
        CloseHandle(h);
        h = none;
    }
    return h;
}

/* The socket below what other programs may have put in front of it; 0 with the error. */
static SOCKET base_of(SOCKET s) {
    SOCKET b;
    DWORD n;
    if (WSAIoctl(s, SIO_BASE_HANDLE, NULL, 0, &b, sizeof b, &n, NULL, NULL) == 0) {
        return b;
    }
    /* Some of them don't know the question; this one gets past them. */
    if (WSAGetLastError() != WSAENOTSOCK &&
        WSAIoctl(s, SIO_BSP_HANDLE_POLL, NULL, 0, &b, sizeof b, &n, NULL, NULL) == 0 && b != s) {
        return base_of(b);
    }
    return 0;
}

static ULONG events_for(uint32_t what) {
    return ((what & 1U << ZX_IN) != 0 ? asks_for[ZX_IN] : 0) |
           ((what & 1U << ZX_OUT) != 0 ? asks_for[ZX_OUT] : 0);
}

/* The three return 0 if a packet will come, otherwise the error of Windows. */
static DWORD ask_socket(request *r, port *t, SOCKET s) {
    file *f = r->of;
    SOCKET b = __atomic_load_n(&f->base, __ATOMIC_RELAXED);
    if (b == 0) {
        b = base_of(s);
        if (b == 0) {
            /* Not always set: a program in front of the socket may have answered with itself. */
            DWORD e = (DWORD)WSAGetLastError();
            return e != 0 ? e : (DWORD)WSAENOTSOCK;
        }
        __atomic_store_n(&f->base, b, __ATOMIC_RELAXED);
    }
    r->with = device(t, r->fd);
    if (r->with == NULL) {
        return GetLastError();
    }
    r->afd = (afd_poll){.timeout.QuadPart = INT64_MAX, .count = 1, .handle = (HANDLE)b,
                        .events = events_for(r->what)};
    NTSTATUS e = NtDeviceIoControlFile(r->with, NULL, NULL, r, (IO_STATUS_BLOCK *)(void *)&r->o,
                                       AFD_POLL, &r->afd, sizeof r->afd, &r->afd, sizeof r->afd);
    return e < 0 ? RtlNtStatusToDosError(e) : 0;
}

/* Not for an event that resets itself: the packet would use up its signal, and the caller finds
 * it reset. */
static DWORD ask_handle(request *r, port *t, HANDLE h) {
    r->packet = new_packet();
    if (r->packet == NULL) {
        return packets.create == NULL ? ERROR_PRIVILEGE_NOT_HELD : ERROR_NO_SYSTEM_RESOURCES;
    }
    BOOLEAN already;
    NTSTATUS e = packets.send(r->packet, t->h, h, (void *)(uintptr_t)FOR_FILE, r, 0, 0, &already);
    return e < 0 ? RtlNtStatusToDosError(e) : 0;
}

/* Reading nothing from a pipe ends when there is something, or nobody writes any more. The event
 * of the call leads to the port, not the pipe itself: a pipe belongs to one port forever, and
 * all other calls for it would report there too. */
static DWORD ask_pipe(request *r, port *t, HANDLE h) {
    static char none[1];
    r->event = CreateEventW(NULL, TRUE, FALSE, NULL);
    if (r->event == NULL) {
        return GetLastError();
    }
    /* Before the call: from then on a packet has to come. */
    DWORD e = ask_handle(r, t, r->event);
    if (e != 0) {
        return e;
    }
    r->o.hEvent = r->event;
    r->with = h;
    if (!ReadFile(h, none, 0, NULL, &r->o) && GetLastError() != ERROR_IO_PENDING) {
        /* The caller sees why when it reads. */
        r->with = NULL;
        SetEvent(r->event);
    }
    return 0;
}

/* Asks for a file that nobody has asked for; it is locked. 0, or the error. */
static int32_t ask(zx_poller *p, int32_t fd, file *f, uint32_t what) {
    zx_w_file w;
    if (!zx_w_get(fd, &w)) {
        return -EBADF;
    }
    bool handle = what == 1U << ZX_IN && (w.flags & ZX_W_NONBLOCK) != 0;
    if (w.kind != ZX_W_SOCKET && !handle) {
        return -EPERM;
    }
    request *r = calloc(1, sizeof *r);
    if (r == NULL) {
        return -ENOMEM;
    }
    r->of = f;
    r->fd = fd;
    r->what = what;
    r->on = p;
    port *t = p->port;
    DWORD e = w.kind == ZX_W_SOCKET ? ask_socket(r, t, (SOCKET)w.h)
              : w.kind == ZX_W_PIPE ? ask_pipe(r, t, w.h) : ask_handle(r, t, w.h);
    if (e != 0) {
        free_request(r);
        return -zx_w_errno(e);
    }
    /* Its packet may be in the port already: `arrived` waits for the lock. */
    __atomic_store_n(&f->asked, r, __ATOMIC_RELEASE);
    return 0;
}

/* The file is locked. From here on its request is about nothing. */
static void let_go(file *f) {
    request *r = f->asked;
    if (r == NULL) {
        return;
    }
    /* As long as we have the lock, `arrived` doesn't free it. */
    __atomic_store_n(&f->asked, NULL, __ATOMIC_RELAXED);
    if (r->with != NULL) {
        CancelIoEx(r->with, &r->o);
    } else if (r->event != NULL) {
        SetEvent(r->event);
    } else if (packets.cancel(r->packet, TRUE) == 0) {
        /* No packet comes. */
        free_request(r);
    }
}

/* Whoever waits for `what` of the file, which is locked, tries again. All of them: one report may
 * do for several, and those who find nothing wait again. */
static void ready(file *f, int what) {
    __atomic_store_n(&f->seen[what], f->seen[what] + 1, __ATOMIC_RELEASE);
    zx_wait_wake((uint8_t *)&f->q[what], INT64_MAX);
}

/* Makes sure that the request on its way is for `what` too, besides what others wait for. The
 * file is locked. 0, or the error. */
static int32_t ask_for(zx_poller *here, int32_t fd, file *f, int what) {
    int other = what == ZX_IN ? ZX_OUT : ZX_IN;
    bool others = f->q[other].first != NULL;
    zx_poller *on = here;
    if (f->asked != NULL) {
        /* A worker that computes for long doesn't look at its files: one that only a task of
         * another worker is waiting for moves there. */
        on = others || f->q[what].first != NULL ? f->asked->on : here;
        if (on == f->asked->on && (f->asked->what & 1U << what) != 0) {
            return 0;
        }
        let_go(f);
    }
    int32_t e = ask(on, fd, f, 1U << what | (others ? 1U << other : 0));
    if (e != 0 && others) {
        /* Their request is gone. */
        ready(f, other);
    }
    return e;
}

/* The packet of `r` came. */
static void arrived(request *r) {
    file *f = r->of;
    zx_lock(&f->lock);
    /* If not, the file was closed or moved, and the number may belong to another one. */
    if (f->asked == r) {
        __atomic_store_n(&f->asked, NULL, __ATOMIC_RELAXED);
        ULONG asked = events_for(r->what);
        ULONG events = r->packet == NULL && r->o.Internal == 0 ? r->afd.events & asked : 0;
        /* Whatever an error says, whoever waits tries again and finds out. */
        events = events != 0 ? events : asked;
        for (int i = 0; i < 2; i += 1) {
            if ((r->what & 1U << i) == 0) {
                continue;
            }
            /* The request is used up. Those it says nothing about still wait. */
            if ((events & asks_for[i]) != 0 ||
                (f->q[i].first != NULL && ask(r->on, r->fd, f, 1U << i) != 0)) {
                ready(f, i);
            }
        }
    }
    zx_unlock(&f->lock);
    free_request(r);
}

void zx_poll_wait(zx_poller *p, int64_t until) {
    port *t = p->port;
    DWORD ms = INFINITE;
    if (until != ZX_NEVER) {
        int64_t ns = until != 0 ? until - zx_steady_ns() : 0;
        if (ns <= 0) {
            ms = 0;
        } else if (!set_timer(t, until, ns)) {
            int64_t k = (ns - 1) / 1000000 + 1;
            ms = k < INT32_MAX ? (DWORD)k : INT32_MAX;
        }
    }
    OVERLAPPED_ENTRY es[MOST_EVENTS];
    ULONG n = 0;
    if (!GetQueuedCompletionStatusEx(t->h, es, MOST_EVENTS, &n, ms, FALSE)) {
        return;
    }
    for (ULONG i = 0; i < n; i += 1) {
        if (es[i].lpCompletionKey == FOR_POKE) {
            __atomic_exchange_n(&p->poke, 0, __ATOMIC_ACQ_REL);
        } else if (es[i].lpCompletionKey == FOR_TIMER) {
            t->set = false;
        } else {
            arrived((request *)(void *)es[i].lpOverlapped);
        }
    }
}

/* ------------------------------------------------------------ the waiting */

static uint32_t look(int32_t fd, int what) {
    file *f = file_at(fd, true);
    return f == NULL ? 0 : __atomic_load_n(&f->seen[what], __ATOMIC_ACQUIRE);
}

/* `zx_dried` and `zx_dry` stay empty: between two requests nobody would tell us that something
 * came, so a read always tries first. */
static void early(int32_t fd) {
    file *f = file_at(fd, true);
    if (f != NULL) {
        __atomic_store_n(&f->conn, true, __ATOMIC_RELAXED);
    }
}

static void conn(int32_t fd, bool tcp) {
    (void)tcp;
    early(fd);
}

/* The number is about to be free for another file, or belongs to a new one. */
static void forget(int32_t fd) {
    file *f = file_at(fd, false);
    if (f == NULL) {
        return;
    }
    __atomic_store_n(&f->conn, false, __ATOMIC_RELAXED);
    __atomic_store_n(&f->base, 0, __ATOMIC_RELAXED);
    if (__atomic_load_n(&f->asked, __ATOMIC_ACQUIRE) != NULL) {
        zx_lock(&f->lock);
        let_go(f);
        zx_unlock(&f->lock);
    }
}

/* The part of `wait_ready` after the files are known: `ws` has a waiter for each of
 * the `n`, and `r` is the wait of the task. */
static inline __attribute__((always_inline)) int32_t
wait_files(zx_run *run, zx_poller *here, const int32_t *fds, file *const *fs, const uint32_t *seen,
           int n, int what, int64_t until, zx_rest *r, zx_waiter *ws) {
    zx_rest_start(r, run->task);
    int in = 0;
    int32_t e = 0;
    /* The poller that hears about each: a file stays with it while somebody waits. */
    zx_poller *by[2] = {NULL, NULL};
    /* Whoever waits for the outside world continues by itself (`zx_active`). */
    bool mine = true;
    for (; in < n; in += 1) {
        file *f = fs[in];
        zx_lock(&f->lock);
        bool same = f->seen[what] == seen[in];
        e = same ? ask_for(here, fds[in], f, what) : 0;
        if (same && e == 0) {
            zx_wait_add(&f->q[what], &ws[in], r, in + 1);
            by[in] = f->asked->on;
            if (by[in] != here) {
                mine = false;
                __atomic_add_fetch(&by[in]->guests, 1, __ATOMIC_RELAXED);
            }
        }
        zx_unlock(&f->lock);
        if (!same || e != 0) {
            break;
        }
    }
    int32_t how = 1;
    bool rested = false;
    int32_t rests = ZX_RESTS;
    /* One became ready meanwhile, or can't be waited for. If another one has woken us, that
     * wake has to arrive. */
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
        zx_lock(&fs[i]->lock);
        zx_wait_unlink(&fs[i]->q[what], &ws[i]);
        zx_unlock(&fs[i]->lock);
    }
    if (e != 0) {
        return e;
    }
    return how == ZX_LATE ? -ETIMEDOUT : how == ZX_LEAVE ? ZX_LEAVES : 0;
}

/* Two files (the pipes of a process, zex_os_win.c): their waiters are in this frame, which
 * is never the case when waiting for one file. */
__attribute__((noinline)) static int32_t wait_two(zx_run *run, zx_poller *here,
                                                  const int32_t *fds, file *const *fs,
                                                  const uint32_t *seen, int what, int64_t until,
                                                  zx_rest *r) {
    zx_waiter ws[2];
    return wait_files(run, here, fds, fs, seen, 2, what, until, r, ws);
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
        fs[i] = file_at(fds[i], true);
        if (fs[i] == NULL) {
            return fds[i] < 0 ? -EBADF : -ENOMEM;
        }
    }
    zx_file_wait *fw = zx_file_wait_of(run->task);
    fw->packs = n == 1 && what == ZX_IN && __atomic_load_n(&fs[0]->conn, __ATOMIC_RELAXED);
    if (n == 1) {
        return wait_files(run, here, fds, fs, seen, 1, what, until, &fw->rest, &fw->waiter);
    }
    return wait_two(run, here, fds, fs, seen, what, until, &fw->rest);
}

/* ------------------------------------------------------------ what blocks */

/* Threads for system calls that can't be made to wait elsewhere: files, host names,
 * `rt.blocking`. They are created when needed and go away after a while.
 *
 * Code of the program may wait in there for a task, and that task for a file. So
 * some of the threads only make system calls, which end by themselves, and if there
 * are none such a call blocks the worker: it always gets through. */
#define BLOCKING_STACK ((size_t)8 << 20)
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
    ULONG_PTR low, top;
    GetCurrentThreadStackLimits(&low, &top);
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
        run_errand(e, top, low);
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
    /* Windows itself has a guard below each stack, and winpthreads refuses to set one. */
    int e = pthread_attr_setstacksize(&a, BLOCKING_STACK);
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
    __atomic_store_n(&zx_io.away, plain_away, __ATOMIC_RELEASE);
    __atomic_store_n(&zx_io.stdin_turn, stdin_turn, __ATOMIC_RELEASE);
    __atomic_store_n(&zx_io.leave, zx_wait_point, __ATOMIC_RELEASE);
    __atomic_store_n(&zx_io.ready, wait_ready, __ATOMIC_RELEASE);
}
