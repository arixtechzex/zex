#include <stdint.h>
#include <string.h>

/* SipHash as its authors describe it, with `c` rounds for a word and `d` at
 * the end. */
static uint64_t rotl(uint64_t x, int n) {
    return x << n | x >> (64 - n);
}
static void sip_round(uint64_t v[4]) {
    v[0] += v[1]; v[2] += v[3];
    v[1] = rotl(v[1], 13); v[3] = rotl(v[3], 16);
    v[1] ^= v[0]; v[3] ^= v[2];
    v[0] = rotl(v[0], 32);
    v[2] += v[1]; v[0] += v[3];
    v[1] = rotl(v[1], 17); v[3] = rotl(v[3], 21);
    v[1] ^= v[2]; v[3] ^= v[0];
    v[2] = rotl(v[2], 32);
}
uint64_t reference(const uint8_t *p, size_t n, uint64_t k0, uint64_t k1, int c, int d) {
    uint64_t v[4] = {k0 ^ 0x736f6d6570736575u, k1 ^ 0x646f72616e646f6du, k0 ^ 0x6c7967656e657261u,
                     k1 ^ 0x7465646279746573u};
    uint64_t last = (uint64_t)n << 56;
    for (size_t i = 0; i < n / 8 * 8; i += 8) {
        uint64_t m = 0;
        for (int k = 0; k < 8; k++) m |= (uint64_t)p[i + k] << 8 * k;
        v[3] ^= m;
        for (int k = 0; k < c; k++) sip_round(v);
        v[0] ^= m;
    }
    for (size_t i = n / 8 * 8; i < n; i++) last |= (uint64_t)p[i] << 8 * (i % 8);
    v[3] ^= last;
    for (int k = 0; k < c; k++) sip_round(v);
    v[0] ^= last;
    v[2] ^= 0xff;
    for (int k = 0; k < d; k++) sip_round(v);
    return v[0] ^ v[1] ^ v[2] ^ v[3];
}

/* The key of the process (runtime/zex_rt.c). */
extern uint64_t zx_hash_key[3];

uint64_t key_part(int i) {
    return zx_hash_key[i];
}
void set_key(uint64_t k0, uint64_t k1) {
    zx_hash_key[0] = k0;
    zx_hash_key[1] = k1;
}
