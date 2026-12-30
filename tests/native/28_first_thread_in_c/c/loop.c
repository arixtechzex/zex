#include <stdint.h>
#include <time.h>
#include <unistd.h>

/* Of the runtime (zex_task.c), for a call of the library that keeps the first thread. */
void zx_task_give_up(void);

static int64_t ms_now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (int64_t)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

/* As the loop of a window: calls back every 5 ms, and comes back when it is told to, or
 * after `ms`. */
void c_loop(int ms, int (*tick)(void *), void *arg) {
    int64_t end = ms_now() + ms;
    zx_task_give_up();
    while (ms_now() < end) {
        usleep(5000);
        if (tick(arg) != 0) {
            return;
        }
        zx_task_give_up();
    }
}
