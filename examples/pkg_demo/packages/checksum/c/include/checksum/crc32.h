#include <stddef.h>
#include <stdint.h>

/* The CRC-32 of the `n` bytes at `p`, after `crc`, that of what came before. */
uint32_t checksum_crc32(uint32_t crc, const uint8_t *p, size_t n);
