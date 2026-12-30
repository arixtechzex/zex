/* The size of the stack of this thread. */
#define _GNU_SOURCE
#include <pthread.h>
#include <stddef.h>
#if !defined(__APPLE__)
#include <sys/resource.h>
#endif

size_t c_stack(void) {
#if defined(__APPLE__)
    return pthread_get_stacksize_np(pthread_self());
#else
    /* The stack of the process grows to the limit of the moment: with none, to 8 MiB. */
    struct rlimit r;
    if (getrlimit(RLIMIT_STACK, &r) == 0 && r.rlim_cur > (rlim_t)64 << 20) {
        r.rlim_cur = (rlim_t)8 << 20;
        setrlimit(RLIMIT_STACK, &r);
    }
    pthread_attr_t a;
    size_t size = 0;
    if (pthread_getattr_np(pthread_self(), &a) == 0) {
        pthread_attr_getstacksize(&a, &size);
        pthread_attr_destroy(&a);
    }
    return size;
#endif
}

/* Where the stack is now: also with ASan, which keeps variables elsewhere. What is at `p` may
 * be looked at, for all that the caller knows: so it has to be there. */
void *volatile c_seen;

size_t c_here(void *p) {
    c_seen = p;
    return (size_t)__builtin_frame_address(0);
}

/* C calls `f` once, and has a frame of its own meanwhile. */
void c_calls(void (*f)(void)) {
    volatile int here = 1;
    f();
    here = 0;
    (void)here;
}
