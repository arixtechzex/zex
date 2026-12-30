#include <stddef.h>
#include <unistd.h>

/* In place of that of the system. */
int getentropy(void *p, size_t n) {
    (void)p;
    (void)n;
    return -1;
}
