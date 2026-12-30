// Runs `zex_sql_probe` on a thread with a stack of `size` bytes: the stack of
// a task (1 MiB in a debug build, 256 KiB in a release build), the size the
// limit of levels of `std.db.sql` is measured on. With AddressSanitizer, whose
// frames are larger, it is four times that.
#define _GNU_SOURCE
#include <pthread.h>
#include <stdint.h>

#if defined(__has_feature)
#if __has_feature(address_sanitizer)
#define WITH_ASAN 1
#endif
#endif
#if defined(__SANITIZE_ADDRESS__) || defined(WITH_ASAN)
enum { STACK_TIMES = 4 };
#else
enum { STACK_TIMES = 1 };
#endif

extern int32_t zex_sql_probe(int32_t depth, int32_t kind);

static int32_t args[2];
static int32_t got;

static void *body(void *p) {
    (void)p;
    got = zex_sql_probe(args[0], args[1]);
    return NULL;
}

int32_t on_thread(int32_t depth, int32_t kind, int64_t size) {
    pthread_attr_t a;
    pthread_t t;
    if (pthread_attr_init(&a) != 0 || pthread_attr_setstacksize(&a, (size_t)size * STACK_TIMES) != 0) {
        return -1;
    }
    args[0] = depth;
    args[1] = kind;
    got = -1;
    if (pthread_create(&t, &a, body, NULL) != 0) {
        return -1;
    }
    pthread_join(t, NULL);
    pthread_attr_destroy(&a);
    return got;
}
