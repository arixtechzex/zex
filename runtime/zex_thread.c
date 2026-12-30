/* Threads of the operating system (spec §32.2). */
#if defined(__APPLE__)
#define _DARWIN_C_SOURCE
#else
#define _GNU_SOURCE
#endif

#define ZX_RUNTIME
#include "zex_ctx.h"
#include "zex_rt.h"
#include "zex_wait.h"

#include <errno.h>
#include <pthread.h>
#include <time.h>
#include <unistd.h>

/* Never the libc default for a thread: that is 128 KiB with musl and 512 KiB on macOS.
 * Only what is touched takes memory. */
#define THREAD_STACK ((size_t)8 << 20)
/* Larger than what one probe of a frame reaches (PROBE_REACH in zex_rt.c). */
#define THREAD_GUARD ((size_t)128 << 10)

static void *thread_main(void *arg) {
    zx_job *j = arg;
    zx_fp_default();
    zx_here = &j->r.c;
    uintptr_t here = (uintptr_t)__builtin_frame_address(0);
    j->r.stack_top = here + 4096;
    j->r.stack_low = here - THREAD_STACK;
    void *alt = zx_watch_thread();
    zx_job_run(j);
    zx_here = NULL;
    zx_unwatch_thread(alt);
    zx_job_end(j);
    zx_one_less();
    return NULL;
}

uint8_t *zx_thread_start(uint8_t *f, uint8_t *g) {
    zx_job *j = zx_job_new((const zx_fn *)(void *)f, sizeof(zx_job));
    if (j == NULL) {
        return NULL;
    }
    if (g != NULL) {
        /* The group can tell it to end. */
        zx_wait_leaving();
        zx_group_add(g, j);
    }
    pthread_attr_t a;
    pthread_t t;
    pthread_attr_init(&a);
    pthread_attr_setdetachstate(&a, PTHREAD_CREATE_DETACHED);
    int e = pthread_attr_setstacksize(&a, THREAD_STACK);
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
