/* The few C library declarations FreeRTOS needs. This build has no C
 * library: memset and friends come from libqecbench.a (Rust's
 * compiler_builtins, the same routines krust uses). */
#ifndef KRUST_FREERTOS_STRING_H
#define KRUST_FREERTOS_STRING_H
#include <stddef.h>
void *memset(void *s, int c, size_t n);
void *memcpy(void *restrict d, const void *restrict s, size_t n);
void *memmove(void *d, const void *s, size_t n);
int memcmp(const void *a, const void *b, size_t n);
size_t strlen(const char *s);
#endif
