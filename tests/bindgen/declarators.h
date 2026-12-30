/* What is said about one declarator is not about the next. */
void d_exit(int code) __attribute__((noreturn)), d_next(int a);
__attribute__((noreturn)) void d_both(void), d_both_too(void);
void d_first(void), d_second(void) __attribute__((noreturn)), d_third(void);
void d_callback(void (*a)(void) __attribute__((noreturn)));
typedef void (*d_never)(int) __attribute__((noreturn));
struct d_way { void (*out)(void) __attribute__((noreturn)), (*back)(void); };
typedef d_never *d_nevers;
struct d_more { d_never *a; d_nevers b; void (**c)(void); };
void d_deep(d_never *a, d_nevers b, int (*c)(d_never a, void (*b)(void)));
void d_ways(__attribute__((noreturn)) void (*a)(void), void (*b)(void), d_never c, struct d_way *d);
void d_after(void);
int d_bad(int a) __asm__("another_name"), d_good(int a);
struct d_s { int a __attribute__((aligned(16))), b; } d_variable, *d_pointer(void);
typedef void d_fn(void) __attribute__((noreturn)), d_fn_too(void);
void d_types(d_fn *a, d_fn_too *b);

/* A type among the parameters is another one than that outside. */
struct d_in d_scoped(struct d_in { int x; } p);
int d_enum(enum d_e { D_HIDDEN } a);
struct d_in { char c; };
void d_outside(struct d_in *a);

/* C compilers do not agree on what this is for. */
struct __attribute__((packed)) d_before;
struct d_before { char a; int b; };
void d_packed(struct d_before *a);
void d_last(void);
