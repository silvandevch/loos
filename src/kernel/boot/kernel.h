/* Internal interfaces of the stage-0 kernel. */
#ifndef LOOS_KBOOT_KERNEL_H
#define LOOS_KBOOT_KERNEL_H
#include <stdint.h>
#include <stddef.h>
#include "bootinfo.h"

/* crates/kffi/src/log.rs: COM1 and the console */
void serial_putc(char c);
void serial_direct(void);   /* the machine is about to stop: what is logged is sent at once */
void serial_puts(const char *s);
void serial_hex(uint64_t v);
void serial_dec(uint64_t v);
static inline void outb(uint16_t p, uint8_t v) { __asm__ volatile("outb %0,%1" : : "a"(v), "Nd"(p)); }
static inline uint16_t inw(uint16_t p) { uint16_t v; __asm__ volatile("inw %1,%0" : "=a"(v) : "Nd"(p)); return v; }
static inline void outw(uint16_t p, uint16_t v) { __asm__ volatile("outw %0,%1" : : "a"(v), "Nd"(p)); }
static inline uint8_t inb(uint16_t p) { uint8_t v; __asm__ volatile("inb %1,%0" : "=a"(v) : "Nd"(p)); return v; }
static inline void outl(uint16_t p, uint32_t v) { __asm__ volatile("outl %0,%1" : : "a"(v), "Nd"(p)); }
static inline uint32_t inl(uint16_t p) { uint32_t v; __asm__ volatile("inl %1,%0" : "=a"(v) : "Nd"(p)); return v; }
static inline uint64_t rdmsr(uint32_t m) { uint32_t lo, hi; __asm__ volatile("rdmsr" : "=a"(lo), "=d"(hi) : "c"(m)); return (uint64_t)hi << 32 | lo; }
static inline void wrmsr(uint32_t m, uint64_t v) { __asm__ volatile("wrmsr" : : "c"(m), "a"((uint32_t)v), "d"((uint32_t)(v >> 32))); }

/* bugcheck.c + trap.S */
void trap_init(const struct loos_bootinfo *bi);         /* IDT, TSS with IST stacks, stack guard page */
void bugcheck_selftest(const char *what);               /* loos.bugcheck=pf|ud|gp|manual */

/* crates/kffi (Rust, no_std) */
size_t loos_kbugcheck_name(uint32_t code, char *out, size_t cap);

/* kalloc.c */
void kalloc_init(const struct loos_bootinfo *bi);
void kalloc_pmm_init(void);                          /* hand both arenas to the buddy PMM (crates/kffi/src/pmm.rs) */
void *kalloc(uint64_t size, uint64_t align);        /* NULL when out of memory */
void *kalloc_high(uint64_t size, uint64_t align);   /* prefers RAM above 4 GiB; falls back to kalloc */
void kfree(void *p);                                 /* return a kalloc/kalloc_high block to the PMM pool */
uint64_t kalloc_free(void);
uint64_t kalloc_total(void);                        /* bytes in the kernel-allocator arena */
uint64_t kalloc_used(void);                         /* bytes handed out by kalloc + kalloc_high */

/* ktime.c */
void time_init(void);
uint64_t time_us(void);
uint32_t time_ms(void);
void udelay(uint64_t us);
void rtc_time(int *hour, int *minute, int *second);
uint64_t rtc_unix(void);                                 /* CMOS clock as unix seconds (UTC assumed) */
void krandom(uint8_t *out, size_t n);                  /* RDRAND when present, else TSC/PIT/RTC jitter */

/* vm.c: map device memory (uncached identity mapping) into the live page tables */
int vm_map_mmio(uint64_t phys, uint64_t len);
int vm_protect(uint64_t va, uint64_t len, int writable, int executable);   /* per-page W^X adjustment (splits large leaves) */

/* pci.c */
struct pci_dev { uint8_t bus, dev, fn; uint16_t vendor, device; uint8_t class_code, subclass, prog_if; };
int pci_scan(struct pci_dev *out, int max);                               /* every function found */
uint32_t pci_read32(const struct pci_dev *d, uint8_t off);
void pci_write32(const struct pci_dev *d, uint8_t off, uint32_t v);
uint64_t pci_bar(const struct pci_dev *d, int index, uint64_t *size);     /* memory BAR base (64-bit aware); size via sizing */
void pci_enable(const struct pci_dev *d);                                 /* memory space + bus mastering */

/* acpi.c */
#define ACPI_MAX_CPUS 256
struct acpi_cpus {
    uint32_t count;                         /* enabled processors found in the MADT */
    uint32_t apic_id[ACPI_MAX_CPUS];
    uint64_t lapic_phys;
    int ok;
};
int acpi_parse_madt(uint64_t rsdp_phys, struct acpi_cpus *out);
int acpi_poweroff(void);   /* S5 via FADT + DSDT _S5_; returns only if the machine did not turn off */

/* smp.c */
uint32_t smp_start_aps(const struct loos_bootinfo *bi, const struct acpi_cpus *c);   /* returns CPUs online incl. BSP */
void smp_wake_aps(void);                                                            /* IPI all APs: drain their run queues */
uint32_t smp_online_count(void);
void smp_tlb_shootdown(uint64_t from, uint64_t to);                                 /* flush [from,to) on every other CPU (vm.c) */

int lapic_use_xapic(void);                                                           /* leaves x2APIC mode; 0 if the CPU cannot */

/* cpu.c: per-CPU GDT/TSS/IST/stack/LAPIC state for application processors */
#define SMP_MAX_CPUS 32
struct tss64 {
    uint32_t r0;
    uint64_t rsp[3];
    uint64_t r1;
    uint64_t ist[7];
    uint64_t r2;
    uint16_t r3;
    uint16_t iomap;
} __attribute__((packed));
struct cpu_local {
    uint8_t gdt[128] __attribute__((aligned(16)));
    struct tss64 tss;
    uint8_t ist[2][8192] __attribute__((aligned(16)));
    uint8_t utrap[8192] __attribute__((aligned(16)));   /* ring-3 trap stack (TSS.rsp0) */
    uint8_t ucpu[80] __attribute__((aligned(16)));      /* usermode.S per-CPU block */
    uint8_t stack[131072] __attribute__((aligned(16))); /* kernel stack: what the processor does between threads */
    uint32_t apic_id;
    volatile uint32_t online;
};
extern struct cpu_local cpu_locals[SMP_MAX_CPUS];
void cpu_init_ap(uint32_t cpu);
void trap_load_idt(void);

/* vm.c: page-table inspection used for the W^X self check */
uint64_t vm_pte(uint64_t cr3, uint64_t vaddr, uint64_t *page_size);
int vm_unmap_page(uint64_t cr3, uint64_t vaddr);
uint64_t vm_virt_to_phys(const struct loos_bootinfo *bi, const void *p);

/* user.c + usermode.S + crates/kffi/src/user.rs: ring 3 */
void user_init(void);
void cpu_idle_us(uint32_t us);             /* sleep the boot CPU until the APIC timer or an interrupt */
void user_init_ap(uint32_t cpu);
int user_timer_ok(void);
int user_timer_ok_cpu(uint32_t cpu);
void user_timer_arm(uint32_t us), user_timer_stop(void), user_timer_eoi(void);
void user_timer_arm_cpu(uint32_t cpu, uint32_t us), user_timer_stop_cpu(uint32_t cpu), user_timer_eoi_cpu(uint32_t cpu);
uint32_t user_xstate_features(void), user_xstate_size(void);
int user_tags(void);
void kgdt_load(void);
#endif
