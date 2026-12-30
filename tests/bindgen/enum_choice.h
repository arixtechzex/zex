typedef enum { KIND_NONE, KIND_TEXT, KIND_LAST = 9 } kind;
enum level { LEVEL_LOW = -1, LEVEL_HIGH };
enum plain { PLAIN };

kind c_kind(enum level l, enum plain p);
struct item { kind kind; };
