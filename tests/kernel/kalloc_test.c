/* Host test for the stage-0 bump allocator (src/kernel/boot/kalloc.c).
 * The allocator works on physical addresses from the boot memory map; the
 * fake map below points at host memory and vm_pte() pretends every address
 * is identity-mapped with 2 MiB pages, so nothing here is dereferenced. */
#define LOOS_KALLOC_HOST_TEST 1
#include <stdio.h>
#include <string.h>
#include "../../src/kernel/boot/kernel.h"

uint64_t vm_pte(uint64_t cr3, uint64_t va, uint64_t *page_size)
{
    (void)cr3;
    if (page_size) *page_size = 0x200000;
    return va | 1;
}

/* PMM stubs: the host test exercises the pre-PMM bump path only (the buddy
 * PMM itself is covered by crates/kmem tests and the QEMU boot tests). */
int loos_pmm_live(void) { return 0; }
void *loos_pmm_alloc(uint64_t size, uint64_t align, int prefer_high) { (void)size; (void)align; (void)prefer_high; return 0; }
void loos_pmm_free(void *p) { (void)p; }
void loos_pmm_init(uint64_t a, uint64_t b, uint64_t c, uint64_t d) { (void)a; (void)b; (void)c; (void)d; }
uint64_t loos_pmm_free_bytes(void) { return 0; }
uint64_t loos_pmm_total_bytes(void) { return 0; }

#include "../../src/kernel/boot/kalloc.c"

#define CHECK(cond, msg) \
    do { \
        if (!(cond)) { fprintf(stderr, "FAIL: %s\n", msg); return 1; } \
    } while (0)

int main(void)
{
    static struct loos_mem_entry entries[2] = {
        { 0x100000ull,      0x300000ull, LOOS_MEM_USABLE, 0 },
        { 0x100000000ull,   0x400000ull, LOOS_MEM_USABLE, 0 },
    };
    static struct loos_bootinfo bi;
    memset(&bi, 0, sizeof(bi));
    bi.mmap_phys = (uint64_t)(uintptr_t)entries;
    bi.mmap_count = 2;
    kalloc_init(&bi);

    void *a = kalloc(100, 16);
    void *b = kalloc(100, 4096);
    CHECK(a && b && a != b, "distinct bump allocations");
    CHECK((uintptr_t)a % 16 == 0 && (uintptr_t)b % 4096 == 0, "power-of-two alignment honoured");

    /* Non-power-of-two alignment used to produce a garbage pointer via
     * (x + align - 1) & ~(align - 1); it must now be refused. */
    CHECK(kalloc(16, 24) == NULL, "non-power-of-two alignment rejected");
    CHECK(kalloc(16, 3) == NULL, "odd alignment rejected");
    /* Align-up overflow must not wrap into the arena. */
    CHECK(kalloc(16, 1ull << 63) == NULL, "huge alignment rejected");
    CHECK(kalloc_high(16, 1ull << 63) == NULL, "huge high alignment rejected");
    CHECK(kalloc(UINT64_MAX - 8, 16) == NULL, "overflowing size rejected");
    CHECK(kalloc_high(UINT64_MAX - 8, 16) == NULL, "overflowing high size rejected");

    /* Exhaustion: the low arena was 3 MiB; a request larger than what
     * remains fails cleanly and the allocator keeps working afterwards. */
    CHECK(kalloc(64ull << 20, 4096) == NULL, "oversized low allocation rejected");
    void *c = kalloc(4096, 4096);
    CHECK(c && c != a && c != b, "small allocation still works after failures");

    void *h = kalloc_high(8192, 4096);
    CHECK(h && (uintptr_t)h >= 0x100000000ull, "high allocation lands above 4 GiB");
    CHECK(kalloc_used() > 0 && kalloc_total() >= kalloc_used(), "accounting sane");
    kfree(a);            /* pre-PMM pointer: documented no-op, must not crash or corrupt */
    kfree(NULL);
    kalloc_pmm_init();   /* stubbed live=0: bump state untouched */
    CHECK(kalloc(4096, 4096) != NULL, "bump still serves after stubbed PMM init");
    return 0;
}
