/* `struct`: by value, behind pointers, in each other, with names that Zex
   does not have. */
typedef struct {
    double x, y;
} point;

struct node {
    struct node *next, **all;
    const char *name;
    int (*visit)(struct node *n, void *data);
    struct {
        int never_seen;
    } *inner;
    point at;
    unsigned char bytes[2][3];
    _Bool on;
    char c;
    long long last;
};

/* Its name comes first here, and in the list of `type` its place is this. */
struct late;
void r_late(struct late *l);
struct late {
    int type, match, self, type_;
    enum state { READY, DONE = 7 } state;
};

typedef struct big {
    struct late all[4];
    const point *const where_;
} big_t, *big_ptr;

point r_middle(point a, point b);
big_t r_big(struct big b, big_ptr p);
double r_sum(const struct node *list);

/* Pointers without a type in Zex are still pointers. */
struct strange {
    int (*row)[4];
    void (*print)(const char *, ...);
    long double *wide;
    __builtin_va_list *args;
    union word { int i; float f; } *word;
    struct elsewhere *opaque;
};

/* Two spaces of names: a tag and a function. */
struct stat { int size; };
int stat(const char *path, struct stat *out);
