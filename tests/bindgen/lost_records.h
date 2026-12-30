/* What has no type in Zex: pointers to it are given around all the same. */
union value { int i; double d; };
struct flags { unsigned a : 3, b : 5; };
struct tail { int n; char data[]; };
struct old_tail { int n; char data[0]; };
struct nameless { union { int i; float f; }; int n; };
struct inner { struct { int a; } in; };
struct has_union { int kind; union value v; };
struct wide { long double w; };
struct vectors { float v __attribute__((vector_size(16))); };
struct packed { char a; int b; } __attribute__((packed));
struct __attribute__((aligned(32))) early { char a; };
struct aligned { char a; } __attribute__((aligned(16)));
struct field { char a; int b __attribute__((aligned(8))); };
struct empty {};
struct atomic { _Atomic int a; };
#pragma pack(push, 1)
struct tight { char a; int b; };
struct bytes { char a, b; };
#pragma pack(pop)
struct loose { char a; int b; };

void p_all(union value *, struct flags *, struct tail *, struct old_tail *, struct nameless *,
           struct inner *, struct has_union *, struct wide *, struct vectors *, struct packed *,
           struct aligned *, struct field *, struct empty *, struct atomic *, struct tight *, struct early *);
void v_union(union value);
void v_flags(struct flags);
struct tail v_tail(void);
void v_has_union(struct has_union);
void v_packed(struct packed);
void v_bytes(struct bytes, struct loose);
int v_variable;
static inline int v_inline(int a) { return a; }
long double v_wide(void);
_Complex double v_complex(void);
__int128 v_huge(void);
typedef unsigned __int128 v_wide_number __attribute__((aligned(16)));
typedef __signed__ __int128 v_signed_number;
