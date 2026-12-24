/* Boot allocator, two phases:
 *  1. Bump allocation from the largest usable RAM range below 4 GiB (always identity mapped), and
 *     kalloc_high() from RAM above 4 GiB for memory without a 32-bit address limit (the Rust heap).
 *  2. Once kalloc_pmm_init() runs (right after kalloc_init in kmain), both entry points delegate to
 *     the buddy PMM in crates/kffi/src/pmm.rs, which owns whatever the bump phase had not yet handed
 *     out; allocations become reclaimable with kfree(). The bump cursors freeze at that point, so
 *     pre-PMM allocations are never reissued. See pmm.rs for the bootstrap ordering. */
#include "kernel.h"

extern int loos_pmm_live(void);
extern void *loos_pmm_alloc(uint64_t size, uint64_t align, int prefer_high);
extern void loos_pmm_free(void *p);
extern void loos_pmm_init(uint64_t low_base, uint64_t low_end, uint64_t high_base, uint64_t high_end);
extern uint64_t loos_pmm_free_bytes(void);
extern uint64_t loos_heap_free_bytes(void);        /* crates/kffi/src/lib.rs: pages the Rust heap has and does not use */
extern uint64_t loos_pmm_total_bytes(void);

static uint64_t cur, end;
static uint64_t hcur, hend;   /* largest usable range above 4 GiB that the live page tables identity-map */
static uint64_t cur0, hcur0;  /* start of those ranges (before anything was allocated) */

/* Privileged on real hardware; the host test (tests/kernel/kalloc_test.c) stubs it out. */
static uint64_t read_cr3(void)
{
#ifdef LOOS_KALLOC_HOST_TEST
    return 0;
#else
    uint64_t v; __asm__ volatile("mov %%cr3, %0" : "=r"(v)); return v;
#endif
}

void kalloc_init(const struct loos_bootinfo *bi)
{
    const struct loos_mem_entry *m = (const struct loos_mem_entry *)(uintptr_t)bi->mmap_phys;
    uint64_t best = 0;
    for (uint32_t i = 0; i < bi->mmap_count; i++) {
        if (m[i].type != LOOS_MEM_USABLE) continue;
        uint64_t b = m[i].base < 0x100000 ? 0x100000 : m[i].base;         /* stay out of low memory */
        uint64_t e = m[i].base + m[i].length;
        if (e < m[i].base) continue;                                      /* range wraps the address space */
        if (e > 0x100000000ull) e = 0x100000000ull;
        if (e <= b || e - b <= best) continue;
        best = e - b; cur = b; end = e; cur0 = b;
    }
    /* RAM above 4 GiB: the loader identity-maps it with 2 MiB pages as far as its table arena allowed,
     * so only the mapped prefix of a range is used. */
    uint64_t cr3 = read_cr3(), hbest = 0;
    for (uint32_t i = 0; i < bi->mmap_count; i++) {
        if (m[i].type != LOOS_MEM_USABLE) continue;
        uint64_t b = m[i].base < 0x100000000ull ? 0x100000000ull : m[i].base, e = m[i].base + m[i].length;
        if (e < m[i].base || e <= b) continue;
        uint64_t mapped = b;
        while (mapped < e) {
            uint64_t ps = 0, pte = vm_pte(cr3, mapped, &ps);
            if (!pte || !ps || (pte & 0x000ffffffffff000ull & ~(ps - 1)) != (mapped & ~(ps - 1))) break;   /* not identity */
            mapped = (mapped & ~(ps - 1)) + ps;
        }
        if (mapped > e) mapped = e;
        if (mapped > b && mapped - b > hbest) { hbest = mapped - b; hcur = b; hend = mapped; hcur0 = b; }
    }
}

/* Alignment must be a power of two (0 means 16); anything else is refused
 * rather than fed to (x + align - 1) & ~(align - 1), which would silently
 * hand back a misaligned pointer into the arena. Align-up overflow of the
 * cursor is likewise refused. */
static int align_up_checked(uint64_t v, uint64_t align, uint64_t *out)
{
    if (align & (align - 1)) return 0;
    if (v > UINT64_MAX - (align - 1)) return 0;
    *out = (v + align - 1) & ~(align - 1);
    return 1;
}

void *kalloc_high(uint64_t size, uint64_t align)
{
    if (!align) align = 16;
    if (align & (align - 1)) return 0;
    if (loos_pmm_live()) return loos_pmm_alloc(size, align, 1);   /* buddy PMM: high arena, then low */
    uint64_t a;
    if (!align_up_checked(hcur, align, &a)) return 0;
    if (!hend || a > hend || size > hend - a) return kalloc(size, align);   /* no high RAM left: fall back below 4 GiB */
    hcur = a + size;
    return (void *)(uintptr_t)a;
}

void *kalloc(uint64_t size, uint64_t align)
{
    if (!align) align = 16;
    if (align & (align - 1)) return 0;                            /* PMM and bump alike refuse bad alignment */
    if (loos_pmm_live()) return loos_pmm_alloc(size, align, 0);   /* DMA32 callers stay below 4 GiB */
    uint64_t a;
    if (!align_up_checked(cur, align, &a)) return 0;
    if (a > end || size > end - a) return 0;
    cur = a + size;
    return (void *)(uintptr_t)a;
}

/* Returns a kalloc/kalloc_high block to the PMM. A no-op for NULL, for
 * blocks handed out by the pre-PMM bump phase, and before the PMM is live:
 * the buddy validates pool ranges and allocation starts, so a foreign
 * pointer can never corrupt the pool (it is simply ignored). */
void kfree(void *p)
{
    if (p && loos_pmm_live()) loos_pmm_free(p);
}

/* Hands both arenas to the buddy PMM (crates/kffi/src/pmm.rs) and logs the result. */
void kalloc_pmm_init(void)
{
    loos_pmm_init(cur0, end, hcur0, hend);
#ifndef LOOS_KALLOC_HOST_TEST
    if (loos_pmm_live()) {
        serial_puts("pmm: buddy online, free ");
        serial_dec(loos_pmm_free_bytes() >> 20);
        serial_puts(" MiB of ");
        serial_dec(loos_pmm_total_bytes() >> 20);
        serial_puts(" MiB pooled\n");
    } else {
        serial_puts("pmm: no usable arena, bump allocator retained\n");
    }
#endif
}

/* Bump cursors for the PMM bootstrap snapshot (see pmm.rs). */
uint64_t kalloc_bump_low_cursor(void) { return cur; }
uint64_t kalloc_bump_high_cursor(void) { return hcur; }

uint64_t kalloc_free(void)
{
    if (loos_pmm_live()) return loos_pmm_free_bytes() + loos_heap_free_bytes();
    return (end - cur) + (hend - hcur);
}

/* Size and occupancy of the kernel-allocator arenas (RAM outside them may still be in use).
 * Once the PMM is live these describe the pooled ranges (bump-era handouts excluded). */
uint64_t kalloc_total(void)
{
    if (loos_pmm_live()) return loos_pmm_total_bytes();
    return (end - cur0) + (hend - hcur0);
}
uint64_t kalloc_used(void)
{
    if (loos_pmm_live()) return loos_pmm_total_bytes() - kalloc_free();
    return (cur - cur0) + (hcur - hcur0);
}
