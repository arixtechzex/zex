// Runs a function of the program on a thread that the program did not make.
#include <pthread.h>
#include <stddef.h>

extern void show_all(void);

static void *run(void *unused) {
    (void)unused;
    show_all();
    return NULL;
}

int t25_on_a_thread(void) {
    pthread_t t;
    int e = pthread_create(&t, NULL, run, NULL);
    return e != 0 ? e : pthread_join(t, NULL);
}
