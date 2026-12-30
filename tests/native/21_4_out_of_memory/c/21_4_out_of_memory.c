// A small heap in place of the one of the C library.
#include <stddef.h>
#include <string.h>

static _Alignas(16) unsigned char heap[1 << 20];
static size_t used;

void *malloc(size_t n) {
    size_t need = ((n + 15) & ~(size_t)15) + 16;
    if (n > sizeof heap || need > sizeof heap - used) {
        return NULL;
    }
    unsigned char *p = heap + used;
    used += need;
    memcpy(p, &n, sizeof n);
    return p + 16;
}

void free(void *p) { (void)p; }

void *realloc(void *p, size_t n) {
    void *q = malloc(n);
    if (p != NULL && q != NULL) {
        size_t old;
        memcpy(&old, (unsigned char *)p - 16, sizeof old);
        memcpy(q, p, old < n ? old : n);
    }
    return q;
}
