/* Names that mean something in Zex, or that are not there. */
void n_words(int type, int loop, int self, int match, int ok);
void n_none(int, char *, int);
void n_same(int type, int type_, int);
void n_types(int i32, int c_int, int str, int _, int err, int it);

/* The linker knows these, and Zex cannot say them. */
int match(int a);
int print(int a);
int error(int a);
int c_int(int a);
int main(void);

/* Words that are only special in some places. */
int select(int a);
int test(int a);
int view(int a);

/* Tags have their own names in C. */
struct select;
struct List;
struct status;
extern int status;
void n_tags(struct select *a, struct List *b, struct status *c);

int tiếng_việt(int a);
int a$b(int a);
