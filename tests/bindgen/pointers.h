struct sink;
typedef struct sink sink;
typedef struct _stream _hidden, stream;
typedef struct { int x; } point;
struct with_body { struct sink *to; };
union word;
typedef int (*compare)(const void *, const void *);
typedef void visit(sink *, int);
typedef char name[16];

void *p_void(const void *a, void **b, void *const *c);
const char *p_chars(const char *restrict a, char *const b, volatile int *c);
double p_arrays(double a[], const int b[8], int argc, char *argv[], const name n);
sink *p_types(struct sink *a, stream *b, _hidden **c, const point *d);
void p_more(struct with_body *a, union word *b);

void p_functions(compare a, int (*b)(void), visit *c, visit d, void e(int));
void (*p_signal(int sig, void (*handler)(int)))(int);
compare *p_table(compare *a);

int p_format(char *out, unsigned long n, const char *format, ...);
