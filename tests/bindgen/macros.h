/* Constants from `#define`: what has a value that does not change. */
#define M_INT 42
#define M_HEX 0xffU
#define M_OCTAL (017)
#define M_NEGATIVE -5
#define M_LONG 1L << 40
#define M_TOP 0x80000000
#define M_MOST 18446744073709551615ULL
#define M_LEAST (-9223372036854775807L - 1)
#define M_CHAR 'x'
#define M_DOUBLE 1.5
#define M_SMALL -2.5e-3
#define M_FLOAT 0.1f
#define M_OTHER (M_INT * 2 > 80 ? M_HEX : 0)
#define M_SIZE sizeof(struct m_pair)
#define M_CAST ((unsigned char)300)
#define M_ENUM (M_TWO + 1)
#define M_TEXT "a \"b\" {c} \\ \n"
#define M_TWO_TEXTS "one " M_LAST
#define M_LAST "two"

struct m_pair { int a; char b; };
enum { M_ONE = 1, M_TWO };
int m_function(int a);

/* These are no constants of their own. */
#define M_EMPTY
#define M_ONE M_ONE
#define m_function(a) m_function(a)

/* Not translated, each for its own reason. */
#define M_CALL(a) (a)
#define M_WORD int
#define M_POINTER ((void *)0)
#define M_LIST { 1, 2 }
#define M_CALLS m_function(1)
#define M_ZERO (1 / 0)
#define M_OVER (2147483647 + 1)
#define M_LINE __LINE__
#define M_FILE __FILE__
#define M_LINES (M_LINE + 1)
#define M_WIDE L"wide"
#define M_BYTES "\xff\0"
#define M_LONG_DOUBLE 1.5L
#define M_SUFFIX 12abc
#define M_GONE 1
#undef M_GONE
#define str 5
#define while 6
