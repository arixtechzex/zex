#include <errno.h>
#include <stdarg.h>
#include <stdint.h>
#include <string.h>

/* Far more stack than a task has. */
long long c_deep(int n) {
    volatile char room[2 << 20];
    memset((char *)room, n, sizeof room);
    return room[0] + room[sizeof room - 1];
}

int c_call(int (*f)(int), int x) {
    volatile char room[300000];
    room[0] = 1;
    int r = f(x);
    return r + room[0] - 1;
}

double c_mean(int n, ...) {
    va_list a;
    double s = 0;
    va_start(a, n);
    for (int i = 0; i < n; i += 1) {
        s += va_arg(a, double);
    }
    va_end(a);
    return s / n;
}

struct pair {
    int32_t a;
    double b;
};

struct pair c_swap(struct pair p) {
    return (struct pair){(int32_t)p.b, (double)p.a};
}

int c_fails(void) {
    errno = 42;
    return -1;
}

int c_errno(void) { return errno; }

static int calls;
void c_nothing(void) { __atomic_add_fetch(&calls, 1, __ATOMIC_RELAXED); }
int c_calls(void) { return __atomic_load_n(&calls, __ATOMIC_RELAXED); }

typedef int (*back)(int);
back c_which(back a, back b, _Bool first) { return first ? a : b; }
