/* Uses up memory, for boot/memory_test.sh.
 *   memhog fill        writes new pages until it is ended
 *   memhog cold <MiB>  fills that much with text-like bytes, sleeps, then checks every byte (compressed meanwhile or not)
 *   memhog small       a small program that prints a line a second and must survive */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

static unsigned char want(size_t i) { return (i & 63) < 48 ? (unsigned char)(i >> 12) : (unsigned char)(i * 2654435761u >> 13); }

int main(int argc, char **argv)
{
    setvbuf(stdout, 0, _IOLBF, 0);
    if (argc > 1 && !strcmp(argv[1], "fill")) {
        for (size_t mib = 0;; mib++) {
            unsigned *p = mmap(0, 1 << 20, 3, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
            if (p == MAP_FAILED) { puts("HOG: refused"); return 1; }
            unsigned x = (unsigned)mib * 2654435761u + 1;
            for (int i = 0; i < 1 << 18; i++) { x ^= x << 13; x ^= x >> 17; x ^= x << 5; p[i] = x; }   /* nothing to compress */
            if (mib % 64 == 0) printf("HOG: %zu MiB\n", mib);
        }
    }
    if (argc > 2 && !strcmp(argv[1], "cold")) {
        size_t n = (size_t)atoi(argv[2]) << 20;
        unsigned char *p = malloc(n);
        for (size_t i = 0; i < n; i++) p[i] = want(i);
        printf("COLD: %s MiB written\n", argv[2]);
        sleep(argc > 3 ? atoi(argv[3]) : 12);
        size_t bad = 0;
        for (size_t i = 0; i < n; i++) bad += p[i] != want(i);
        printf("COLD: %zu bytes are wrong\n", bad);
        return bad != 0;
    }
    for (int i = 0; i < 40; i++) { printf("SMALL: %d\n", i); sleep(1); }
    return 0;
}
