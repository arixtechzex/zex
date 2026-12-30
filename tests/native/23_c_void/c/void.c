/* The other side of 23_c_void. All that these functions know of the program is `void *`. */
#include <stddef.h>

void c_each(int n, void (*f)(void *), void *arg) {
    for (int i = 0; i < n; i += 1) {
        f(arg);
    }
}

typedef struct {
    void *me;
    void *(*next)(void *);
} source;

int c_drain(source *s) {
    int n = 0;
    while (s->next(s->me) != NULL) {
        n += 1;
    }
    return n;
}

static void add_ten(void *p) {
    *(int *)p += 10;
}

static void *same(void *p) {
    return p;
}

void (*c_adder(void))(void *) {
    return add_ten;
}

source c_source(void *me) {
    return (source){me, same};
}
