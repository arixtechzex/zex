/* Channels and `select` (spec §29): values go from one task or thread to another.
 * What a value is, only `lib/std/rt/channel.zex` knows; here it is bytes with one owner,
 * and moving them is a copy under the channel's lock.
 *
 * A waiter provides the slot for its value (`zx_waiter.slot`), in its own frame. The
 * other side fills or empties that slot before it wakes the waiter, and only after
 * it has claimed it, so a `select` gets one value at most.
 *
 * `select` holds the locks of everything it looks at, while it looks and while it
 * gets in line, in the order of their addresses. Nobody else holds two of them. */
#if defined(__APPLE__)
#define _DARWIN_C_SOURCE
#else
#define _GNU_SOURCE
#endif

#define ZX_RUNTIME
#include "zex_ctx.h"
#include "zex_rt.h"
#include "zex_wait.h"

#include <stdlib.h>
#include <string.h>

typedef struct zx_chan {
    /* Those waiting to send. Its lock guards everything here. */
    zx_waitq senders;
    /* Those waiting to receive. Its own lock isn't used. */
    zx_waitq receivers;
    int64_t cap, len, first;
    size_t size;
    bool closed;
    uint8_t *ring;
} zx_chan;

enum { NOT_YET = 0, MOVED = 1, CLOSED = 2, LEAVE = 3 };

static zx_chan *chan(uint8_t *c) {
    return (zx_chan *)(void *)c;
}

uint8_t *zx_chan_new(int64_t cap, int64_t size) {
    zx_chan *c = calloc(1, sizeof *c);
    size_t all;
    if (c == NULL || __builtin_mul_overflow((size_t)cap, (size_t)size, &all)) {
        free(c);
        return NULL;
    }
    c->cap = cap;
    c->size = (size_t)size;
    if (all > 0 && (c->ring = malloc(all)) == NULL) {
        free(c);
        return NULL;
    }
    return (uint8_t *)c;
}

static uint8_t *cell(const zx_chan *c, int64_t i) {
    return c->ring + (size_t)((c->first + i) % c->cap) * c->size;
}

static void copy(void *to, const void *from, size_t size) {
    if (size > 0) {
        memcpy(to, from, size);
    }
}

static void push(zx_chan *c, const void *from) {
    copy(cell(c, c->len), from, c->size);
    c->len += 1;
}

static void pop(zx_chan *c, void *to) {
    copy(to, cell(c, 0), c->size);
    c->first = c->first + 1 == c->cap ? 0 : c->first + 1;
    c->len -= 1;
}

bool zx_chan_left(uint8_t *ch, uint8_t *to) {
    zx_chan *c = chan(ch);
    if (c->len == 0) {
        return false;
    }
    pop(c, to);
    return true;
}

void zx_chan_free(uint8_t *ch) {
    free(chan(ch)->ring);
    free(ch);
}

/* The two operations as far as they go without waiting. The channel is locked. A waiter
 * that has to continue is returned in `wake`. */
static int32_t send_now(zx_chan *c, const void *slot, zx_rest **wake) {
    if (c->closed) {
        return CLOSED;
    }
    /* Somebody is waiting to receive, so there is nothing in the ring. */
    zx_waiter *w = zx_wait_claim(&c->receivers);
    if (w != NULL) {
        copy(w->slot, slot, c->size);
        w->moved = true;
        *wake = w->rest;
        return MOVED;
    }
    if (c->len < c->cap) {
        push(c, slot);
        return MOVED;
    }
    return NOT_YET;
}

static int32_t recv_now(zx_chan *c, void *slot, zx_rest **wake) {
    zx_waiter *w;
    if (c->len > 0) {
        pop(c, slot);
        /* There is room for the one that has waited longest. */
        w = zx_wait_claim(&c->senders);
        if (w != NULL) {
            push(c, w->slot);
        }
    } else {
        w = zx_wait_claim(&c->senders);
        if (w == NULL) {
            return c->closed ? CLOSED : NOT_YET;
        }
        copy(slot, w->slot, c->size);
    }
    if (w != NULL) {
        w->moved = true;
        *wake = w->rest;
    }
    return MOVED;
}

static int32_t one(zx_chan *c, bool sends, uint8_t *slot) {
    zx_rest *wake = NULL;
    zx_lock(&c->senders.lock);
    int32_t how = sends ? send_now(c, slot, &wake) : recv_now(c, slot, &wake);
    if (how != NOT_YET) {
        zx_unlock(&c->senders.lock);
        if (wake != NULL) {
            zx_rest_wake(wake);
        }
        zx_shake();
        return how;
    }
    zx_thread_rest s;
    zx_waiter w;
    zx_waitq *q = sends ? &c->senders : &c->receivers;
    zx_rest *r = zx_rest_begin(&s);
    w.slot = slot;
    w.moved = false;
    zx_wait_add(q, &w, r, 1);
    zx_unlock(&c->senders.lock);
    if (zx_rest_here(r, ZX_NEVER, false) <= 0) {
        zx_lock(&c->senders.lock);
        zx_wait_unlink(q, &w);
        zx_unlock(&c->senders.lock);
        return LEAVE;
    }
    return w.moved ? MOVED : CLOSED;
}

int32_t zx_chan_send(uint8_t *ch, uint8_t *slot) {
    return one(chan(ch), true, slot);
}

int32_t zx_chan_recv(uint8_t *ch, uint8_t *slot) {
    return one(chan(ch), false, slot);
}

void zx_chan_close(uint8_t *ch) {
    zx_chan *c = chan(ch);
    zx_waiter *w;
    zx_lock(&c->senders.lock);
    c->closed = true;
    while ((w = zx_wait_claim(&c->senders)) != NULL ||
           (w = zx_wait_claim(&c->receivers)) != NULL) {
        zx_rest_wake(w->rest);
    }
    zx_unlock(&c->senders.lock);
}

int64_t zx_chan_len(uint8_t *ch) {
    zx_chan *c = chan(ch);
    zx_lock(&c->senders.lock);
    int64_t len = c->len;
    zx_unlock(&c->senders.lock);
    return len;
}

bool zx_chan_closed(uint8_t *ch) {
    zx_chan *c = chan(ch);
    zx_lock(&c->senders.lock);
    bool closed = c->closed;
    zx_unlock(&c->senders.lock);
    return closed;
}

/* -------------------------------------------------------------- select */

static int32_t *lock_of(const zx_arm *a) {
    return a->does == ZX_ARM_WAIT ? &((zx_job *)(void *)a->on)->waiters.lock
                                  : &chan(a->on)->senders.lock;
}

static zx_waitq *queue_of(const zx_arm *a) {
    return a->does == ZX_ARM_WAIT   ? &((zx_job *)(void *)a->on)->waiters
           : a->does == ZX_ARM_SEND ? &chan(a->on)->senders
                                    : &chan(a->on)->receivers;
}

/* Where the search for a ready arm starts: not always at the same one. */
/* Not inlined: a task may continue on another thread after it was suspended, and a C
 * compiler may keep the address of a thread variable across a call. */
__attribute__((noinline)) static uint32_t anywhere(void) {
    __asm__ volatile("" ::: "memory");
    static _Thread_local uint32_t x;
    if (x == 0) {
        x = (uint32_t)((uintptr_t)&x >> 4) ^ (uint32_t)zx_steady_ns();
        x |= 1;
    }
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    return x;
}

/* The arms in the order of their locks. */
static void in_order(const zx_arm *arms, int64_t *order, int64_t n) {
    for (int64_t i = 0; i < n; i += 1) {
        int64_t at = i;
        for (; at > 0 && (uintptr_t)lock_of(&arms[order[at - 1]]) > (uintptr_t)lock_of(&arms[i]);
             at -= 1) {
            order[at] = order[at - 1];
        }
        order[at] = i;
    }
}

static void lock_all(const zx_arm *arms, const int64_t *order, int64_t n, bool lock) {
    for (int64_t k = 0; k < n; k += 1) {
        int32_t *l = lock_of(&arms[order[k]]);
        /* Two arms may use the same channel. */
        if (k > 0 && l == lock_of(&arms[order[k - 1]])) {
            continue;
        }
        if (lock) {
            zx_lock(l);
        } else {
            zx_unlock(l);
        }
    }
}

/* Does the first arm that can be done at once, starting from a random one; -1: none. */
static int64_t ready(zx_arm *arms, int64_t n, zx_rest **wake) {
    int64_t from = n > 1 ? (int64_t)(anywhere() % (uint32_t)n) : 0;
    for (int64_t k = 0; k < n; k += 1) {
        int64_t i = (from + k) % n;
        zx_arm *a = &arms[i];
        if (a->does == ZX_ARM_WAIT) {
            if (((zx_job *)(void *)a->on)->done) {
                return i;
            }
            continue;
        }
        int32_t how = a->does == ZX_ARM_SEND ? send_now(chan(a->on), a->slot, wake)
                                             : recv_now(chan(a->on), a->slot, wake);
        if (how != NOT_YET) {
            a->moved = how == MOVED;
            return i;
        }
    }
    return -1;
}

static int64_t select_with(zx_arm *arms, int64_t n, int64_t until, bool waits, int64_t *order,
                           zx_waiter *ws) {
    zx_rest *wake = NULL;
    in_order(arms, order, n);
    lock_all(arms, order, n, true);
    int64_t i = ready(arms, n, &wake);
    if (i >= 0 || !waits) {
        lock_all(arms, order, n, false);
        if (wake != NULL) {
            zx_rest_wake(wake);
        }
        zx_shake();
        return i >= 0 ? i : n;
    }
    zx_thread_rest s;
    zx_rest *r = zx_rest_begin(&s);
    for (int64_t k = 0; k < n; k += 1) {
        ws[k].slot = arms[k].slot;
        ws[k].moved = false;
        zx_wait_add(queue_of(&arms[k]), &ws[k], r, (int32_t)k + 1);
    }
    lock_all(arms, order, n, false);
    int32_t how = zx_rest_here(r, until, false);
    /* After this nobody finds the others any more. */
    for (int64_t k = 0; k < n; k += 1) {
        if (k + 1 != how) {
            int32_t *l = lock_of(&arms[k]);
            zx_lock(l);
            zx_wait_unlink(queue_of(&arms[k]), &ws[k]);
            zx_unlock(l);
        }
    }
    if (how > 0) {
        arms[how - 1].moved = ws[how - 1].moved;
        return how - 1;
    }
    return how == ZX_LATE ? n : -1;
}

/* The `else` of a `select` is a place where others may run. Not for `offer` and `poll`
 * of `lib/std/rt/channel.zex`, whose caller may hold a lock: they pass 0 for `ns`. */
static int64_t or_turn(int64_t i, int64_t n, int64_t ns, bool waits) {
    void (*f)(void) = __atomic_load_n(&zx_tasks.turn, __ATOMIC_ACQUIRE);
    if (i == n && !waits && ns < 0 && f != NULL) {
        f();
    }
    return i;
}

int64_t zx_chan_select(uint8_t *list, int64_t n, int64_t ns, bool waits) {
    enum { FEW = 8 };
    zx_arm *arms = (zx_arm *)(void *)list;
    int64_t until = ZX_NEVER;
    if (ns >= 0 && __builtin_add_overflow(zx_steady_ns(), ns, &until)) {
        until = ZX_NEVER;
    }
    if (n <= FEW) {
        int64_t order[FEW];
        zx_waiter ws[FEW];
        return or_turn(select_with(arms, n, until, waits, order, ws), n, ns, waits);
    }
    int64_t *order = malloc((size_t)n * sizeof *order);
    zx_waiter *ws = malloc((size_t)n * sizeof *ws);
    if (order == NULL || ws == NULL) {
        zx_fatal("there is no memory for a `select`");
    }
    int64_t i = select_with(arms, n, until, waits, order, ws);
    free(order);
    free(ws);
    return or_turn(i, n, ns, waits);
}
