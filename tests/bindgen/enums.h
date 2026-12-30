/* `enum`: a number with a constant for each name. */
enum color { RED, GREEN = 5, BLUE, };
typedef enum { LOW = -3, HIGH = LOW + 2 * 8 } level;
enum bits { BIT_A = 1 << 0, BIT_B = 1 << 4, BIT_ALL = BIT_A | BIT_B, BIT_TOP = 1u << 31 };
enum { NAMELESS = 'a', ALSO = sizeof(long) };
typedef enum color paint;

int e_paint(enum color c, level l, enum bits b);
paint e_mix(paint *a);

struct picture {
    enum color front;
    enum { FLAT, ROUND } shape;
};

/* Not translated. */
enum huge { HUGE_ = 1LL << 40 };
enum { WHAT = (int)1.5 };
enum color2 { str, type, self };
/* gcc and clang do not agree on the type of BIT_A | BIT_B here. */
#define E_BITS (BIT_A | BIT_B)
#define E_FLAT (READY_OR_NOT | 2)
enum { READY_OR_NOT = 1 };
