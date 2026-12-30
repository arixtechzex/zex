/* Every number of C, however its words are ordered, and the names that say
 * how large a number is. */
typedef unsigned long size_t;
typedef long ptrdiff_t, intptr_t, ssize_t;
typedef unsigned long uintptr_t;
typedef signed char int8_t;
typedef short int16_t;
typedef int int32_t;
typedef unsigned char uint8_t;
typedef unsigned short uint16_t;
typedef unsigned int uint32_t;
typedef unsigned long uint64_t;
typedef long int64_t;
typedef size_t count_t;
typedef int bool32;
/* A name that says something else than it is in C: it is what it is. */
typedef float uint128_t;

char f_char(char a, signed char b, unsigned char c);
short f_short(short a, short int b, signed short c, int short unsigned d);
int f_int(int a, signed b, unsigned c, unsigned int d);
long f_long(long a, long int b, int long signed c, unsigned long d);
long long f_longlong(long long a, long int long b, unsigned long long c);
float f_float(float a);
double f_double(double a);
_Bool f_bool(_Bool a);
void f_void(void);

void f_sizes(int8_t a, int16_t b, int32_t c, int64_t d);
void f_unsigned(uint8_t a, uint16_t b, uint32_t c, uint64_t d);
size_t f_machine(size_t a, ssize_t b, ptrdiff_t c, intptr_t d, uintptr_t e);
count_t f_again(count_t a, bool32 b, uint128_t c);

/* Two in one declaration, and a function declared through its type. */
int f_one(int a), f_two(int b, int c);
typedef int unary(int);
unary f_three;
int f_int(int a, signed b, unsigned c, unsigned int d);
