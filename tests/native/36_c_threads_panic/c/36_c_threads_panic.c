// Calls a function of the program on eight threads at once, which the program did not make.
#include <pthread.h>
#include <stddef.h>

enum { THREADS = 8 };

static void (*call)(void);
static int here;

static void *run(void *unused) {
    (void)unused;
    // Nobody goes before all are here.
    __atomic_add_fetch(&here, 1, __ATOMIC_SEQ_CST);
    while (__atomic_load_n(&here, __ATOMIC_SEQ_CST) < THREADS) {
    }
    call();
    return NULL;
}

void t36_on_threads(void (*f)(void)) {
    pthread_t t[THREADS];
    call = f;
    for (int i = 0; i < THREADS; i++) {
        if (pthread_create(&t[i], NULL, run, NULL) != 0) {
            return;
        }
    }
    for (int i = 0; i < THREADS; i++) {
        pthread_join(t[i], NULL);
    }
}
