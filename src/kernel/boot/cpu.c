/* Per-CPU bring-up for application processors.
 *
 * Every AP gets its own GDT (only the TSS descriptor differs), TSS with its own ring-3 and IST stacks,
 * GS block for usermode.S, kernel scheduling stack, and a pointer to its local-APIC EOI register. The
 * shared IDT is loaded from the TSS each CPU uses, so the same selector 0x40 selects the right TSS.
 */
#include "kernel.h"

struct cpu_local cpu_locals[SMP_MAX_CPUS] __attribute__((aligned(4096)));

static const uint64_t gdt_base[7] = {
    0,
    0x00af9a000000ffffull,              /* 0x08 kernel code */
    0x00cf92000000ffffull,              /* 0x10 kernel data */
    0,
    0x00cffa000000ffffull,              /* 0x20 user code, 32-bit */
    0x00cff2000000ffffull,              /* 0x28 user data */
    0x00affa000000ffffull,              /* 0x30 user code, 64-bit */
};

/* The kernel drives the local APIC through its memory window. Firmware of newer machines may hand over in x2APIC mode, where
 * that is off: go back (only through "disabled"), unless the processor has been told to refuse. */
int lapic_use_xapic(void)
{
    uint64_t base = rdmsr(0x1b);
    if (!(base & (1u << 10))) return 1;
    uint32_t a = 7, b, c = 0, d;
    __asm__ volatile("cpuid" : "+a"(a), "=b"(b), "+c"(c), "=d"(d));
    if ((d & (1u << 29)) && (rdmsr(0x10a) & (1u << 21)) && (rdmsr(0xbd) & 1)) return 0;   /* LEGACY_XAPIC_DISABLED */
    wrmsr(0x1b, base & ~0xc00ull);
    wrmsr(0x1b, (base & ~0xc00ull) | 0x800);
    return 1;
}

static void reload_segments(void)
{
    __asm__ volatile(
        "pushq $0x08\n"
        "leaq 1f(%%rip), %%rax\n"
        "pushq %%rax\n"
        "lretq\n"
        "1:\n"
        "movw $0x10, %%ax\n"
        "movw %%ax, %%ds\n"
        "movw %%ax, %%es\n"
        "movw %%ax, %%ss\n"
        "xorl %%eax, %%eax\n"
        "movw %%ax, %%fs\n"
        "movw %%ax, %%gs\n"
        ::: "rax", "memory");
}

void cpu_init_ap(uint32_t cpu)
{
    if (cpu >= SMP_MAX_CPUS) return;
    struct cpu_local *c = &cpu_locals[cpu];
    /* GDT: the shared segments, a 16-byte TSS descriptor at 0x40, and room for the running thread's own (as in entry.S). */
    uint64_t *gdt = (uint64_t *)c->gdt;
    for (int i = 0; i < 16; i++) gdt[i] = i < 7 ? gdt_base[i] : 0;
    uint64_t base = (uint64_t)(uintptr_t)&c->tss;
    uint64_t limit = sizeof(c->tss) - 1;
    gdt[8] = (limit & 0xffff) | ((base & 0xffffff) << 16) | (0x89ull << 40) | (((limit >> 16) & 0xf) << 48) | (((base >> 24) & 0xff) << 56);
    gdt[9] = base >> 32;
    struct { uint16_t limit; uint64_t base; } __attribute__((packed)) gdtr = { 16 * 8 - 1, (uint64_t)(uintptr_t)gdt };
    __asm__ volatile("lgdt %0" : : "m"(gdtr) : "memory");
    reload_segments();

    for (uint32_t i = 0; i < sizeof(c->tss); i++) ((uint8_t *)&c->tss)[i] = 0;
    c->tss.rsp[0] = (uint64_t)(uintptr_t)(c->utrap + sizeof c->utrap);
    c->tss.ist[0] = (uint64_t)(uintptr_t)(c->ist[0] + sizeof c->ist[0]);
    c->tss.ist[1] = (uint64_t)(uintptr_t)(c->ist[1] + sizeof c->ist[1]);
    c->tss.iomap = (uint16_t)sizeof c->tss;
    __asm__ volatile("ltr %w0" : : "r"(0x40));

    trap_load_idt();

    uint64_t cr3, cr4;
    __asm__ volatile("movq %%cr3, %0" : "=r"(cr3));
    __asm__ volatile("movq %%cr4, %0" : "=r"(cr4));
    cr4 |= (1ull << 9) | (1ull << 10);                     /* OSFXSR, OSXMMEXCPT: SSE usable if user code lands here */
    __asm__ volatile("movq %0, %%cr4" : : "r"(cr4));

    uint64_t *ucpu = (uint64_t *)c->ucpu;
    ucpu[3] = cr3;
    ucpu[5] = cpu;                                          /* smp::this_cpu */
    ucpu[6] = (uint64_t)(uintptr_t)(c->utrap + sizeof c->utrap);
    wrmsr(0xC0000101u, (uint64_t)(uintptr_t)c->ucpu);      /* kernel GS */
    wrmsr(0xC0000102u, 0);                                 /* user GS (swapgs) */
    lapic_use_xapic();
    user_init_ap(cpu);                                      /* SYSCALL MSRs, XSAVE, per-CPU slice timer */

    /* Local APIC: software-enable and keep a pointer for the IPI stub's EOI. */
    uint64_t apic = rdmsr(0x1b);
    uint32_t id = 0;
    if (apic & (1ull << 11) && !(apic & (1ull << 10))) {
        volatile uint32_t *l = (volatile uint32_t *)(uintptr_t)(apic & 0x000ffffffffff000ull);
        l[0xf0 / 4] = (l[0xf0 / 4] & ~0xffu) | 0x1ff;
        id = l[0x20 / 4] >> 24;
    }
    c->apic_id = id;
    c->online = 1;
    serial_puts("SMP: AP ");
    serial_dec(cpu);
    serial_puts(" up (apic ");
    serial_hex(id);
    serial_puts(")\n");
}
