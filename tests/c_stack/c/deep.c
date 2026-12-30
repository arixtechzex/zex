/* A library of somebody else, built without probes of the stack (`stack_of_c_has_a_guard` in
 * suite.rs builds it so). `deep` goes down to a little above the low end of the stack of its
 * thread, with small frames, and makes one frame of 100 KiB there, of which it touches only the
 * low end: about 80 KiB below the stack. */
#if !defined(__APPLE__)
#define _GNU_SOURCE
#endif
#include <pthread.h>
#include <stdint.h>
#include <sys/mman.h>

#define FRAME ((size_t)100 << 10)
#define NEAR ((uintptr_t)20 << 10)

static uintptr_t low_end(void) {
#if defined(__APPLE__)
    pthread_t me = pthread_self();
    return (uintptr_t)pthread_get_stackaddr_np(me) - pthread_get_stacksize_np(me);
#else
    pthread_attr_t a;
    void *low = NULL;
    size_t size;
    if (pthread_getattr_np(pthread_self(), &a) == 0) {
        pthread_attr_getstack(&a, &low, &size);
        pthread_attr_destroy(&a);
    }
    return (uintptr_t)low;
#endif
}

/* 1: it wrote below the stack. What was there is put back. */
__attribute__((noinline)) static int big(uintptr_t low) {
    volatile unsigned char room[FRAME];
    unsigned char was = room[0];
    room[0] = (unsigned char)(was + 1);
    int below = (uintptr_t)room < low && room[0] != was;
    room[0] = was;
    return below;
}

__attribute__((noinline)) static int down(uintptr_t low) {
    volatile char some[1024];
    some[0] = 1;
    int r = (uintptr_t)__builtin_frame_address(0) - low > NEAR ? down(low) : big(low);
    return r + some[0] - 1;
}

int deep(void) {
    uintptr_t low = low_end();
    /* There is memory where the frame will end: a free place gets some, else something is there
     * already, most often the stack of another thread. The system puts it into no guard. */
    size_t n = (size_t)192 << 10;
    void *want = (void *)(low - ((size_t)256 << 10));
    void *got = mmap(want, n, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    if (got != MAP_FAILED && got != want) {
        munmap(got, n);
    }
    return down(low);
}
