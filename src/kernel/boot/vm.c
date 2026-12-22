#include "kernel.h"
#include <string.h>

/* Walks the live tables (identity mapped at this stage); returns the leaf entry or 0. */
uint64_t vm_pte(uint64_t cr3, uint64_t va, uint64_t *page_size)
{
    uint64_t t = cr3 & 0x000ffffffffff000ull;
    for (int level = 4; level >= 1; level--) {
        uint64_t e = ((const uint64_t *)(uintptr_t)t)[(va >> (12 + 9 * (level - 1))) & 511];
        if (!(e & 1)) return 0;
        if (level == 1 || (e & 0x80)) { if (page_size) *page_size = 1ull << (12 + 9 * (level - 1)); return e; }
        t = e & 0x000ffffffffff000ull;
    }
    return 0;
}

uint64_t vm_virt_to_phys(const struct loos_bootinfo *bi, const void *p)
{
    return bi->kernel_phys + ((uint64_t)(uintptr_t)p - bi->kernel_virt);
}

/* ---- page protections (for in-kernel .sys loading) ---- */
#define PTE_MASK 0x000ffffffffff000ull
#define PTE_PS 0x80ull

static uint64_t *split_leaf(uint64_t *parent_entry, uint64_t base, uint64_t span, uint64_t child_span)
{
    uint64_t old = *parent_entry;
    uint64_t *t = kalloc(4096, 4096);
    if (!t) return 0;
    memset(t, 0, 4096);
    uint64_t n = span / child_span;
    for (uint64_t i = 0; i < n; i++) t[i] = (old & ~PTE_MASK & ~0x80ull) | (base + i * child_span) | 1ull;
    *parent_entry = (uint64_t)(uintptr_t)t | 1ull | 2ull;   /* present + writable table */
    return t;
}

/* Leaf PTE pointer for va, splitting 1 GiB/2 MiB leaves into 4 KiB entries on the way. NULL when unmapped. */
static uint64_t *vm_leaf(uint64_t cr3, uint64_t va)
{
    uint64_t *pml4 = (uint64_t *)(uintptr_t)(cr3 & PTE_MASK);
    uint64_t *e4 = &pml4[(va >> 39) & 511];
    if (!(*e4 & 1ull)) return 0;
    uint64_t *pdpt = (uint64_t *)(uintptr_t)(*e4 & PTE_MASK);
    uint64_t *e3 = &pdpt[(va >> 30) & 511];
    if (!(*e3 & 1ull)) return 0;
    if (*e3 & PTE_PS) {
        if (!split_leaf(e3, va & ~0x3fffffffull, 1ull << 30, 1ull << 21)) return 0;
    }
    uint64_t *pd = (uint64_t *)(uintptr_t)(*e3 & PTE_MASK);
    uint64_t *e2 = &pd[(va >> 21) & 511];
    if (!(*e2 & 1ull)) return 0;
    if (*e2 & PTE_PS) {
        if (!split_leaf(e2, va & ~0x1fffffull, 1ull << 21, 1ull << 12)) return 0;
    }
    uint64_t *pt = (uint64_t *)(uintptr_t)(*e2 & PTE_MASK);
    return &pt[(va >> 12) & 511];
}

/* Sets the writable/executable flags of every already-mapped 4 KiB page covering [va, va+len).
 * 0 ok, -1 when the range wraps the address space or part of it is not mapped (in which case
 * nothing is changed: the range is validated before any leaf is split or modified, apart from
 * a split_leaf allocation failure mid-range). Used to give loaded .sys images per-section
 * protections (text RX, data RW-) without relaxing the kernel image's W^X.
 *
 * SMP: after the local invlpg loop, smp_tlb_shootdown() flushes the range on every other CPU
 * (Rust sender in crates/kffi/src/smp.rs, ktlb_stub receiver on vector 0x22). */
int vm_protect(uint64_t va, uint64_t len, int writable, int executable)
{
    if (len == 0) return 0;
    if (len > UINT64_MAX - va) return -1;
    uint64_t cr3;
    __asm__ volatile("movq %%cr3, %0" : "=r"(cr3));
    const uint64_t first = va & ~0xfffull;
    const uint64_t last = (va + len - 1) & ~0xfffull;
    for (uint64_t a = first;; a += 0x1000) {
        if (!vm_pte(cr3, a, 0)) return -1;
        if (a == last) break;
    }
    for (uint64_t a = first;; a += 0x1000) {
        uint64_t *pte = vm_leaf(cr3, a);
        if (!pte || !(*pte & 1ull)) return -1;
        uint64_t v = *pte & ~((1ull << 63) | 2ull);
        if (!executable) v |= 1ull << 63;
        if (writable) v |= 2ull;
        *pte = v;
        __asm__ volatile("invlpg (%0)" : : "r"((uintptr_t)a) : "memory");
        if (a == last) break;
    }
    smp_tlb_shootdown(first, last + 0x1000);
    return 0;
}

/* Makes the 4 KiB page at va not-present (stack guard). 0 ok, -1 if va is not mapped by a 4 KiB leaf. */
int vm_unmap_page(uint64_t cr3, uint64_t va)
{
    uint64_t t = cr3 & 0x000ffffffffff000ull;
    for (int level = 4; level >= 1; level--) {
        uint64_t *e = &((uint64_t *)(uintptr_t)t)[(va >> (12 + 9 * (level - 1))) & 511];
        if (!(*e & 1) || (level > 1 && (*e & 0x80))) return -1;
        if (level == 1) {
            *e &= ~1ull;
            __asm__ volatile("invlpg (%0)" : : "r"(va) : "memory");
            smp_tlb_shootdown(va & ~0xfffull, (va & ~0xfffull) + 0x1000);
            return 0;
        }
        t = *e & 0x000ffffffffff000ull;
    }
    return -1;
}

/* ---- device memory ---- */
#define PTE_P 1ull
#define PTE_W 2ull
#define PTE_PWT 8ull
#define PTE_PCD 16ull
#define PTE_PS 0x80ull
#define PTE_NX (1ull << 63)
#define PTE_ADDR 0x000ffffffffff000ull

static uint64_t *new_table(void)
{
    uint64_t *t = kalloc(4096, 4096);
    if (t) memset(t, 0, 4096);
    return t;
}

/* Maps [phys, phys+len) uncached, identity (virtual == physical) with 2 MiB pages, in the live page tables. The loader only maps
 * the low 4 GiB (and RAM): 64-bit PCI BARs of NVMe/AHCI controllers can live above that. */
int vm_map_mmio(uint64_t phys, uint64_t len)
{
    if (len == 0) return 0;
    if (len > UINT64_MAX - phys) return -1;
    uint64_t cr3;
    __asm__ volatile("movq %%cr3, %0" : "=r"(cr3));
    uint64_t *pml4 = (uint64_t *)(uintptr_t)(cr3 & PTE_ADDR);
    uint64_t inst_lo = UINT64_MAX, inst_hi = 0;   /* span of leaves installed by this call (for shootdown) */
    for (uint64_t a = phys & ~0x1fffffull; a < phys + len; a += 0x200000) {
        if (a >= (1ull << 47)) goto fail;                                   /* beyond the lower canonical half */
        uint64_t *e4 = &pml4[(a >> 39) & 511];                              /* OVMF may place 64-bit BARs above 512 GiB */
        if (!(*e4 & PTE_P)) {
            uint64_t *t = new_table();
            if (!t) goto fail;
            *e4 = (uint64_t)(uintptr_t)t | PTE_P | PTE_W;
        }
        uint64_t *pdpt = (uint64_t *)(uintptr_t)(*e4 & PTE_ADDR);
        uint64_t *e3 = &pdpt[(a >> 30) & 511];
        if (!(*e3 & PTE_P)) {
            uint64_t *pd = new_table();
            if (!pd) goto fail;
            *e3 = (uint64_t)(uintptr_t)pd | PTE_P | PTE_W;
        } else if (*e3 & PTE_PS) {
            continue;                                                       /* a 1 GiB page already covers it */
        }
        uint64_t *pd = (uint64_t *)(uintptr_t)(*e3 & PTE_ADDR);
        uint64_t *e2 = &pd[(a >> 21) & 511];
        if (*e2 & PTE_P) continue;                                          /* already mapped (RAM or earlier mapping) */
        *e2 = a | PTE_P | PTE_W | PTE_PS | PTE_PWT | PTE_PCD | PTE_NX;
        __asm__ volatile("invlpg (%0)" : : "r"((uintptr_t)a) : "memory");
        if (a < inst_lo) inst_lo = a;
        inst_hi = a + 0x200000;
    }
    if (inst_lo != UINT64_MAX) smp_tlb_shootdown(inst_lo, inst_hi);
    return 0;
fail:
    if (inst_lo != UINT64_MAX) smp_tlb_shootdown(inst_lo, inst_hi);
    return -1;
}
