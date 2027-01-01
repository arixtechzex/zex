/* Threads of the operating system (spec §32.2). */
#if defined(__APPLE__)
#define _DARWIN_C_SOURCE
#else
#define _GNU_SOURCE
#endif

#define ZX_RUNTIME
#if defined(_WIN32)
#include "zex_win.h"
#endif
#include "zex_ctx.h"
#include "zex_rt.h"
#include "zex_wait.h"

#include <errno.h>
#include <pthread.h>
#include <time.h>
#include <unistd.h>

/* Below this not even a panic can be told. Tasks have the same limit. */
#define LEAST_STACK ((size_t)64 << 10)
/* Larger than what one probe of a frame reaches (PROBE_REACH in zex_rt.c). */
#define THREAD_GUARD ((size_t)128 << 10)

/* The rest is what the new thread needs to start. */
typedef struct {
    zx_job j;
    size_t stack;
} thread;

/* Bytes of stack for a thread that asks for `n`: whole pages, and what the system wants at
 * least. 0: more than an address can have. */
static size_t stack_size(int64_t n) {
    size_t least = LEAST_STACK;
#if defined(_WIN32)
    SYSTEM_INFO of;
    GetSystemInfo(&of);
    /* Stacks are reserved in these steps. */
    size_t page = of.dwAllocationGranularity;
#else
    long system = sysconf(_SC_THREAD_STACK_MIN);
    if (system > 0 && (size_t)system > least) {
        least = (size_t)system;
    }
    size_t page = (size_t)sysconf(_SC_PAGESIZE);
#endif
    size_t size = n < 0 || (uint64_t)n < least ? least : (size_t)n;
    if (size > (size_t)INT64_MAX - page - THREAD_GUARD) {
        return 0;
    }
    return (size + page - 1) / page * page;
}

static void *thread_main(void *arg) {
    thread *t = arg;
    zx_job *j = &t->j;
    zx_fp_default();
    zx_here = &j->r.c;
    uintptr_t here = (uintptr_t)__builtin_frame_address(0);
    j->r.stack_top = here + 4096;
    j->r.stack_low = here - t->stack;
    void *alt = zx_watch_thread();
    zx_job_run(j);
    zx_here = NULL;
    zx_unwatch_thread(alt);
    zx_job_end(j);
    zx_one_less();
    return NULL;
}

uint8_t *zx_thread_start(uint8_t *f, uint8_t *g, int64_t stack) {
    zx_job *j = zx_job_new((const zx_fn *)(void *)f, sizeof(thread));
    if (j == NULL) {
        return NULL;
    }
    size_t size = stack_size(stack);
    ((thread *)j)->stack = size;
    if (g != NULL) {
        /* The group can tell it to end. */
        zx_wait_leaving();
        zx_group_add(g, j);
    }
    pthread_attr_t a;
    pthread_t t;
    pthread_attr_init(&a);
    pthread_attr_setdetachstate(&a, PTHREAD_CREATE_DETACHED);
#if defined(__GLIBC__)
    /* It takes the guard out of the stack. */
    size += size != 0 ? THREAD_GUARD : 0;
#endif
    int e = size == 0 ? EINVAL : pthread_attr_setstacksize(&a, size);
    if (e == 0) {
        e = pthread_attr_setguardsize(&a, THREAD_GUARD);
    }
    zx_one_more();
    if (e == 0) {
        e = pthread_create(&t, &a, thread_main, j);
    }
    pthread_attr_destroy(&a);
    if (e != 0) {
        zx_one_less();
        if (g != NULL) {
            zx_group_drop(g, j);
        }
        free(j);
        return NULL;
    }
    return (uint8_t *)j;
}

int64_t zx_thread_cpus(void) {
    return zx_cpus();
}

int64_t zx_thread_id(void) {
    return zx_run_here()->id;
}

void zx_thread_sleep(int64_t ns) {
    struct timespec t = {.tv_sec = (time_t)(ns / 1000000000), .tv_nsec = (long)(ns % 1000000000)};
    while (ns > 0 && nanosleep(&t, &t) != 0 && zx_errno() == EINTR) {
    }
}
