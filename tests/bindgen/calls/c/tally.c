#include "tally.h"

#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>

struct tally {
    const char *name;
    int64_t ns[8];
    size_t len;
};

tally *tally_new(const char *name) {
    tally *t = calloc(1, sizeof *t);
    t->name = name;
    return t;
}

void tally_free(tally *t) { free(t); }

const char *tally_name(const tally *t) { return t->name; }

bool tally_add(tally *t, int64_t n) {
    if (t->len == 8) {
        return false;
    }
    t->ns[t->len++] = n;
    return true;
}

void tally_add_all(tally *t, const int32_t *ns, size_t len) {
    for (size_t i = 0; i < len; i++) {
        tally_add(t, ns[i]);
    }
}

double tally_mean(const tally *t) {
    double s = 0;
    for (size_t i = 0; i < t->len; i++) {
        s += (double)t->ns[i];
    }
    return s / (double)t->len;
}

unsigned char tally_low(const tally *t) { return (unsigned char)t->ns[0]; }

int64_t tally_fold(const tally *t, int64_t start, int64_t (*step)(int64_t, int64_t)) {
    for (size_t i = 0; i < t->len; i++) {
        start = step(start, t->ns[i]);
    }
    return start;
}

int tally_print(char *out, size_t n, const char *format, ...) {
    va_list ap;
    va_start(ap, format);
    int r = vsnprintf(out, n, format, ap);
    va_end(ap);
    return r;
}

tally_point tally_middle(tally_point a, tally_point b) {
    return (tally_point){(a.x + b.x) / 2, (a.y + b.y) / 2};
}

tally_report tally_ask(const tally *t) {
    tally_report r = {t->ns[0], t->ns[0], tally_mean(t), t->name};
    for (size_t i = 0; i < t->len; i++) {
        r.low = t->ns[i] < r.low ? t->ns[i] : r.low;
        r.high = t->ns[i] > r.high ? t->ns[i] : r.high;
    }
    return r;
}

double tally_sum(tally_report r, tally_small s, tally_point p) {
    return (double)r.low + (double)r.high + r.mean + s.a + s.b + p.x + p.y;
}

tally_small tally_next(tally_small s) { return (tally_small){(uint8_t)(s.a + 1), s.b * 2}; }

static int up(const void *a, const void *b) {
    int64_t x = *(const int64_t *)a, y = *(const int64_t *)b;
    return (x > y) - (x < y);
}

static int down(const void *a, const void *b) { return up(b, a); }

void tally_sort(tally *t, tally_order by) {
    qsort(t->ns, t->len, sizeof *t->ns, by == TALLY_UP ? up : down);
}

int64_t tally_hooked(const tally *t, tally_hooks *h) {
    h->seen[0] = h->start != NULL;
    h->seen[2] = h->step != NULL;
    int64_t n = h->start ? h->start() : 100;
    return h->step ? tally_fold(t, n, h->step) : n;
}

static int64_t add(int64_t a, int64_t b) { return a + b; }

int64_t (*tally_default_step(bool is))(int64_t, int64_t) { return is ? add : NULL; }
