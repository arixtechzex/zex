/* The other side of 25_1_layout.zex: the same types, as C lays them out. */
#include <stdalign.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

struct mixed {
    uint8_t a;
    double b;
    uint16_t c;
    int32_t d;
    bool e;
    const char *f;
    uint8_t g[3];
};

struct point {
    float x, y;
};

struct big {
    int64_t n[4];
    struct point p;
};

struct __attribute__((packed)) head {
    uint8_t dst[6];
    uint8_t kind;
    uint32_t size;
    uint16_t tags[2];
    struct point p;
};

struct __attribute__((aligned(32))) wide {
    uint8_t a;
    float b;
};

enum level { LOW = -3, MID = 10, HIGH = 500 };

/* The size and the alignment of type `i`, then where its fields are. */
int64_t c_layout(int i, int what) {
    static const int64_t t[4][9] = {
        {sizeof(struct mixed), alignof(struct mixed), offsetof(struct mixed, a),
         offsetof(struct mixed, b), offsetof(struct mixed, c), offsetof(struct mixed, d),
         offsetof(struct mixed, e), offsetof(struct mixed, f), offsetof(struct mixed, g)},
        {sizeof(struct head), alignof(struct head), offsetof(struct head, dst),
         offsetof(struct head, kind), offsetof(struct head, size),
         offsetof(struct head, tags), offsetof(struct head, p), 0, 0},
        {sizeof(struct wide), alignof(struct wide), offsetof(struct wide, a),
         offsetof(struct wide, b), 0, 0, 0, 0, 0},
        {sizeof(struct big), alignof(struct big), offsetof(struct big, n),
         offsetof(struct big, p), 0, 0, 0, 0, 0},
    };
    return t[i][what];
}

/* Records by value, small and large, both ways. */
struct point c_swap(struct point p) {
    return (struct point){p.y, p.x};
}

struct big c_grow(struct big b, int by) {
    for (int i = 0; i < 4; i++) {
        b.n[i] += by;
    }
    b.p = c_swap(b.p);
    return b;
}

struct mixed c_mixed(struct mixed m) {
    m.a++;
    m.b *= 2;
    m.c--;
    m.d = -m.d;
    m.e = !m.e;
    m.g[2] = m.g[0];
    return m;
}

uint32_t c_head_size(const struct head *h) {
    return h->size + h->tags[1];
}

enum level c_next(enum level l) {
    return l == LOW ? MID : l == MID ? HIGH : LOW;
}

int c_visit(struct point (*f)(struct point, enum level), struct point p) {
    struct point q = f(f(p, LOW), HIGH);
    return (int)(q.x * 100 + q.y);
}
