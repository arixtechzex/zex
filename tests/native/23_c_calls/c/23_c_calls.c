/* The other side of 23_c_calls.zex. */
#include <stdarg.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/* Functions of the program. */
int zex_twice(int x);
double zex_mix(int8_t a, uint16_t b, float c, double d, bool e, int64_t f);

int c_apply(int (*f)(int), int x) {
    return f(f(x));
}

int c_twice_plus(int x, int y) {
    return zex_twice(x) + y;
}

double c_mix(int8_t a, uint16_t b, float c, double d, bool e, int64_t f) {
    return zex_mix(a, b, c, d, e, f);
}

/* Gives back one of its arguments. */
typedef int (*op)(int);
op c_pick(op a, op b, bool first) {
    return first ? a : b;
}

int64_t c_sum(int n, ...) {
    va_list ap;
    va_start(ap, n);
    int64_t s = 0;
    for (int i = 0; i < n; i++) {
        s += va_arg(ap, int64_t);
    }
    va_end(ap);
    return s;
}

struct counter {
    int n;
};

static struct counter one;

struct counter *counter_new(int start) {
    one.n = start;
    return &one;
}

int counter_next(struct counter *c) {
    return c->n++;
}

void counter_reset(struct counter *c) {
    c->n = 0;
}

double c_total(const double *xs, size_t n) {
    double t = 0;
    for (size_t i = 0; i < n; i++) {
        t += xs[i];
    }
    return t;
}
