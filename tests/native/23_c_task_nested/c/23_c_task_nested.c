/* C calls `f` once, and has a frame of its own meanwhile. */
void c_calls(void (*f)(void)) {
    volatile int here = 1;
    f();
    here = 0;
    (void)here;
}
