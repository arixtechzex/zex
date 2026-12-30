/* `typedef`: another name, for what has a type in Zex. */
typedef unsigned int t_word;
typedef t_word t_words[8];
typedef const char *t_name;
typedef int (*t_compare)(const void *, const void *);
typedef t_compare (*t_choose)(t_name);
typedef struct t_box { int a; } t_box, t_crate;
typedef struct t_hidden t_hidden;
typedef struct t_hidden *t_handle;
typedef struct t_hidden t_secret;
typedef void t_nothing;
typedef int t_function(int);
typedef long double t_wide;
typedef _Complex double t_complex;
typedef float t_vector __attribute__((vector_size(16)));
typedef __int128 t_huge;
typedef int t_aligned __attribute__((aligned(32)));
typedef int str;

void t_use(t_word a, t_words b, t_name c, t_compare d, t_choose e, t_box f);
t_handle t_open(t_nothing *x, t_function *f, t_crate *c, t_secret *s);
void t_close(t_handle h, t_hidden *same);

/* Names of what has no other. */
typedef struct { int x; } const t_fixed;
typedef enum { T_A, T_B = 8 } t_pair[2];
void t_show(t_fixed *a, t_fixed b);
