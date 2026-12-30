#include <stddef.h>

typedef struct {
    double sum;
    double largest;
    int count;
    unsigned char above;
} stats;

/* Both are Zex functions. */
double weight(double x, int at);
void say(const char *text, double x);

stats stats_of(const double *p, size_t n, double limit) {
    stats s = {0.0, 0.0, 0, 0};
    for (size_t i = 0; i < n; i++) {
        double x = weight(p[i], (int)i);
        s.sum += x;
        if (i == 0 || x > s.largest) {
            s.largest = x;
        }
        s.above += x > limit;
        s.count++;
    }
    say("sum", s.sum);
    return s;
}
