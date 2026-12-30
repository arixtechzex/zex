/* A small library: numbers are put into a tally, which is asked about them. */
#ifndef TALLY_H
#define TALLY_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

typedef struct tally tally;

tally *tally_new(const char *name);
void tally_free(tally *t);
const char *tally_name(const tally *t);
bool tally_add(tally *t, int64_t n);
void tally_add_all(tally *t, const int32_t *ns, size_t len);
double tally_mean(const tally *t);
unsigned char tally_low(const tally *t);
int64_t tally_fold(const tally *t, int64_t start, int64_t (*step)(int64_t, int64_t));
int tally_print(char *out, size_t n, const char *format, ...);

/* Records by value: in registers, in memory, with numbers of both kinds. */
typedef struct { double x, y; } tally_point;
typedef struct { int64_t low, high; double mean; const char *name; } tally_report;
typedef struct { uint8_t a; float b; } tally_small;
typedef enum { TALLY_UP = 1, TALLY_DOWN = -1 } tally_order;
tally_point tally_middle(tally_point a, tally_point b);
tally_report tally_ask(const tally *t);
double tally_sum(tally_report r, tally_small s, tally_point p);
tally_small tally_next(tally_small s);
void tally_sort(tally *t, tally_order by);

/* Functions that may be missing. */
typedef struct {
    int64_t (*start)(void);
    int64_t (*step)(int64_t, int64_t);
    int seen[3];
} tally_hooks;
int64_t tally_hooked(const tally *t, tally_hooks *hooks);
int64_t (*tally_default_step(bool is))(int64_t, int64_t);

#define TALLY_MAX 8
#define TALLY_NAME "tally"
#define TALLY_HALF 0.5f

/* Two of the C library. */
size_t strlen(const char *s);
int abs(int x);

#endif
