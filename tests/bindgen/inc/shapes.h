typedef struct shape { int sides; enum { OPEN, CLOSED } kind; } shape;
#define SHAPE_MAX 12
#define SHAPE_TEXT "shape"
int i_sides(const shape *s);
