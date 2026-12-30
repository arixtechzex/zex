#define TEXT_(x) #x
#define TEXT(x) TEXT_(x)

int a_pure(int a) __attribute__((pure, nothrow)) __attribute__((visibility("default")));
extern __attribute__((__nonnull__(1), __warn_unused_result__)) int a_before(char *a);
void a_exit(int code) __attribute__((noreturn));
_Noreturn void a_abort(void);
int a_printf(const char *f, ...) __attribute__((format(printf, 1, 2)));
__extension__ long long a_extension(void);
int a_same(int a) __asm__(TEXT(__USER_LABEL_PREFIX__) "a_same");

int a_other(int a) __asm__("another_name");
typedef int wide __attribute__((aligned(16)));
void a_aligned(wide *a);
int a_unknown(int a) __attribute__((section("x,y")));
/* What is said later holds as well. */
int a_later(int a);
int a_later(int a) __asm__("another_name");

#pragma GCC diagnostic push
int a_pragma(int a);
#pragma redefine_extname a_renamed another_name
int a_renamed(int a);
