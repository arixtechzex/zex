#include "counter.h"

int counter_next(void) {
    static int n;
    n += STEP;
    return n;
}
