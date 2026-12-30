#include <errno.h>
#include <stdbool.h>
#include <stdint.h>
#include <sys/socket.h>
#include <sys/types.h>

static int calls, fails;
static bool always;

/* In front of the one of the system. */
ssize_t send(int fd, const void *p, size_t n, int f) {
    if (__atomic_load_n(&always, __ATOMIC_RELAXED) ||
        __atomic_fetch_add(&calls, 1, __ATOMIC_RELAXED) % 3 != 0) {
        __atomic_fetch_add(&fails, 1, __ATOMIC_RELAXED);
        errno = ENOBUFS;
        return -1;
    }
    return sendto(fd, p, n, f, 0, 0);
}

int32_t how_many(void) { return __atomic_load_n(&fails, __ATOMIC_RELAXED); }
void from_now_on(void) { __atomic_store_n(&always, true, __ATOMIC_RELAXED); }
