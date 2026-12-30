// `zx_float_fixed` of the runtime with any room: it says how many bytes it
// wrote, writes no more than `room`, and what it writes is the start of it all.
#include <math.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

size_t zx_float_fixed(uint8_t *out, size_t room, double v, int64_t digits, bool exp);

// How many of many calls were wrong.
int32_t float_rooms(void) {
    static const double v[] = {0.0, 1.5, 0.1, 123456789.125, 9.99e14, 1e15, 1.25e300, 5e-324, INFINITY, NAN};
    static uint8_t all[2048], out[2048];
    int32_t bad = 0;
    for (size_t i = 0; i < sizeof v / sizeof *v; i++) {
        for (int64_t digits = 0; digits <= 40; digits++) {
            for (int exp = 0; exp < 2; exp++) {
                size_t n = zx_float_fixed(all, sizeof all, v[i], digits, exp);
                char c[2048];
                int k = snprintf(c, sizeof c, exp ? "%.*e" : "%.*f", (int)digits, v[i]);
                // Both, or neither, have the bytes before the exponent.
                size_t same = exp && strchr(c, 'e') != NULL ? (size_t)(strchr(c, 'e') - c) + 1 : (size_t)k;
                bad += n < same || (!exp && n != (size_t)k) || memcmp(all, c, same) != 0;
                for (size_t room = 0; room <= n + 8; room++) {
                    memset(out, 0xEE, sizeof out);
                    size_t m = zx_float_fixed(out, room, v[i], digits, exp);
                    // The byte at the end of the room may be a zero of C.
                    bad += m > room || m > n || (room > n + 4 + 21 && m != n);
                    for (size_t j = room; j < room + 32; j++) {
                        bad += out[j] != 0xEE;
                    }
                    size_t sure = m < same ? m : same;
                    bad += memcmp(out, all, sure) != 0;
                }
            }
        }
    }
    return bad;
}
