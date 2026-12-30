/* What has no declaration in Zex. Each costs only itself. */
typedef struct { int x, y; } pair;
union either { int a; float b; };

static int l_static(int a);
static inline int l_inline(int a) { return a; }
inline int l_body(int a) { if (a) { return 1; } return 2; }
int l_both(int a);
inline int l_both(int a) { return a; }
extern int l_variable, l_variables[3];
extern int (*l_function)(int);
long double l_long_double(int a);
int l_long_double_in(int a, long double *b);
_Complex double l_complex(void);
int l_list(int a, __builtin_va_list b);
int l_atomic(_Atomic int *a);
int l_typeof(__typeof__(1 + 1) a);
pair l_struct(void);
int l_struct_in(pair a);
int l_union(union either a);
int l_any();
int l_scoped(struct nowhere *a);
int l_rows(int a[3][4]);
int l_variadic(int (*a)(int, ...));
int setjmp(int *a);
_Static_assert(sizeof(int) == 4, "int");
;
int l_last(int a);
