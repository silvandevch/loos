/* IDT, kernel traps and the bugcheck (stop) path. Crash dumps are built by the Rust kdump crate (crates/kffi). */
#include "kernel.h"
#include <string.h>

/* matches TrapFrame in crates/kffi */
struct ktrap_frame { uint64_t gpr[16], vector, error, rip, cs, rflags; };

extern const uint64_t ktrap_stubs[32];
extern void ktimer_stub(void), kignore_stub(void), kipi_stub(void), ktlb_stub(void), ksys32_stub(void), kirq1_stub(void), kirq4_stub(void), kirq12_stub(void);   /* usermode.S: timer tick, stray interrupts, CPU wakeups, TLB shootdown */
extern char kstack_bottom[], kstack_top[], kstack_guard[];
extern uint64_t kgdt_tss[2];
extern char ucpu[];
uint64_t user_trap_stack_top(void);
int64_t loos_kbugcheck_dump(uint8_t *out, size_t cap, uint32_t code, const uint64_t p[4], const struct ktrap_frame *f, uint64_t cr2, const uint64_t *frames, size_t n);

static struct { uint16_t lo, sel; uint8_t ist, attr; uint16_t mid; uint32_t hi, zero; } __attribute__((packed)) idt[256];
static uint8_t dump_buf[16384];
static int in_bugcheck, test_mode;
static struct { uint32_t r0; uint64_t rsp[3]; uint64_t r1, ist[7], r2; uint16_t r3, iomap; } __attribute__((packed)) tss;
static uint8_t ist_stack[2][8192] __attribute__((aligned(16)));    /* IST1: #DF/#NMI/#MC, IST2: #PF (stack overflow) */
uint64_t kbugcheck_dump_len;                         /* dump_buf holds the last dump (for a later writer) */
const uint8_t *kbugcheck_dump_data = dump_buf;

void trap_init(const struct loos_bootinfo *bi)
{
    tss.rsp[0] = user_trap_stack_top();                 /* ring 3 -> 0 transitions land here */
    tss.ist[0] = (uint64_t)(uintptr_t)(ist_stack[0] + sizeof ist_stack[0]);
    tss.ist[1] = (uint64_t)(uintptr_t)(ist_stack[1] + sizeof ist_stack[1]);
    tss.iomap = sizeof tss;
    uint64_t b = (uint64_t)(uintptr_t)&tss, lim = sizeof tss - 1;
    kgdt_tss[0] = (lim & 0xffff) | (b & 0xffffff) << 16 | 0x89ull << 40 | (lim >> 16 & 0xf) << 48 | (b >> 24 & 0xff) << 56;
    kgdt_tss[1] = b >> 32;
    __asm__ volatile("ltr %w0" : : "r"(0x40));
    for (int i = 0; i < 256; i++) {
        uint64_t h = i < 32 ? ktrap_stubs[i] : i == 0x20 ? (uint64_t)(uintptr_t)ktimer_stub : i == 0x21 ? (uint64_t)(uintptr_t)kipi_stub : i == 0x22 ? (uint64_t)(uintptr_t)ktlb_stub : i == 0x31 ? (uint64_t)(uintptr_t)kirq1_stub : i == 0x34 ? (uint64_t)(uintptr_t)kirq4_stub : i == 0x3c ? (uint64_t)(uintptr_t)kirq12_stub : i == 0x80 ? (uint64_t)(uintptr_t)ksys32_stub : (uint64_t)(uintptr_t)kignore_stub;
        idt[i].lo = (uint16_t)h; idt[i].mid = (uint16_t)(h >> 16); idt[i].hi = (uint32_t)(h >> 32);
        /* int3 / into may be executed by user code (debug breaks, __fastfail checks): as on Linux their gates are
         * DPL 3, so they arrive as #BP/#OF (SIGTRAP/SIGSEGV with the right trap number) instead of #GP. So is int 0x80,
         * the system call of 32-bit code. */
        idt[i].sel = 0x08; idt[i].attr = (i == 3 || i == 4 || i == 0x80) ? 0xEE : 0x8E; idt[i].zero = 0;
        idt[i].ist = (i == 2 || i == 8 || i == 18) ? 1 : i == 14 ? 2 : 0;
    }
    struct { uint16_t lim; uint64_t base; } __attribute__((packed)) p = { sizeof idt - 1, (uint64_t)(uintptr_t)idt };
    __asm__ volatile("lidt %0" : : "m"(p));
    wrmsr(0xC0000101u, (uint64_t)(uintptr_t)ucpu);      /* kernel GS: smp::this_cpu reads the processor's number there */
    if (vm_unmap_page(bi->cr3, (uint64_t)(uintptr_t)kstack_guard) != 0) serial_puts("trap: no stack guard page\n");
    for (const char *c = bi->cmdline; *c; c++) if ((c == bi->cmdline || c[-1] == ' ') && !strncmp(c, "loos.test", 9)) test_mode = 1;
}

/* Load the shared IDT on another CPU (application processors start with IDTR = 0). */
void trap_load_idt(void)
{
    struct { uint16_t lim; uint64_t base; } __attribute__((packed)) p = { sizeof idt - 1, (uint64_t)(uintptr_t)idt };
    __asm__ volatile("lidt %0" : : "m"(p));
}

static size_t walk(uint64_t rbp, uint64_t rip, uint64_t *out, size_t max)
{
    uint64_t lo = (uint64_t)(uintptr_t)kstack_bottom, hi = (uint64_t)(uintptr_t)kstack_top;
    size_t n = 0;
    out[n++] = rip;
    while (n < max && rbp >= lo && rbp + 16 <= hi && !(rbp & 7)) {
        uint64_t *fp = (uint64_t *)(uintptr_t)rbp;
        if (!fp[1]) break;
        out[n++] = fp[1];
        if (fp[0] <= rbp) break;                         /* frames must move up the stack */
        rbp = fp[0];
    }
    return n;
}

/* crates/kffi/src: dump.rs, console.rs */
void loos_dump_save(const uint8_t *dump, size_t len, uint32_t code, const char *name, uint64_t addr);
void loos_stop_screen(const char *name, uint32_t code, uint64_t addr, int percent);

static void reboot(void)
{
    for (int i = 0; i < 100000 && (inb(0x64) & 2); i++) { }
    outb(0x64, 0xFE);                                     /* keyboard controller reset */
    struct { uint16_t l; uint64_t b; } __attribute__((packed)) z = { 0, 0 };
    __asm__ volatile("lidt %0; int3" : : "m"(z));          /* fallback: triple fault */
}

__attribute__((noreturn)) void kbugcheck(uint32_t code, const uint64_t p[4], const struct ktrap_frame *f, uint64_t cr2)
{
    __asm__ volatile("cli");
    if (in_bugcheck++) { outb(0xf4, 0x13); for (;;) __asm__ volatile("hlt"); }   /* nested: stop now */
    serial_direct();
    char name[64]; loos_kbugcheck_name(code, name, sizeof name);
    serial_puts("\n*** STOP "); serial_hex(code); serial_puts(" "); serial_puts(name); serial_puts("\n    params");
    for (int i = 0; i < 4; i++) { serial_puts(" "); serial_hex(p[i]); }
    serial_puts("\n");
    uint64_t frames[32]; size_t nf = 0;
    if (f) {
        serial_puts("    rip "); serial_hex(f->rip); serial_puts(" rsp "); serial_hex(f->gpr[4]);
        serial_puts(" err "); serial_hex(f->error); serial_puts("\n");
        nf = walk(f->gpr[5], f->rip, frames, 32);
        for (size_t i = 0; i < nf; i++) { serial_puts("    #"); serial_dec(i); serial_puts(" "); serial_hex(frames[i]); serial_puts("\n"); }
        int64_t n = loos_kbugcheck_dump(dump_buf, sizeof dump_buf, code, p, f, cr2, frames, nf);
        kbugcheck_dump_len = n > 0 ? (uint64_t)n : 0;
        serial_puts("    dump "); serial_dec(kbugcheck_dump_len); serial_puts(" bytes\n");
    }
    uint64_t addr = f ? f->rip : 0;
    loos_dump_save(dump_buf, (size_t)kbugcheck_dump_len, code, name, addr);
    serial_puts("LoOS kernel: bugcheck\n");
    if (test_mode) { outb(0xf4, 0x13); for (;;) __asm__ volatile("hlt"); }   /* QEMU exit status 39 */
    for (uint32_t t = time_ms(); time_ms() - t < 8000; ) __asm__ volatile("pause");
    loos_stop_screen(name, code, addr, 101);
    reboot();
    for (;;) __asm__ volatile("hlt");
}

static uint64_t nt_status(uint64_t v)
{
    switch (v) {
    case 0: return 0xC0000094; case 3: return 0x80000003; case 6: return 0xC000001D;
    case 13: case 14: return 0xC0000005; default: return 0xC0000005;
    }
}

void ktrap(struct ktrap_frame *f)
{
    if (f->vector == 3) { serial_puts("trap: breakpoint at "); serial_hex(f->rip); serial_puts("\n"); return; }
    uint64_t cr2 = 0, p[4] = { 0 };
    uint32_t code;
    if (f->vector == 14) {
        __asm__ volatile("mov %%cr2, %0" : "=r"(cr2));
        code = 0x50; p[0] = cr2; p[1] = (f->error >> 1) & 1; p[2] = f->rip; p[3] = f->error;
    } else if (f->vector == 8 || f->vector == 18) {
        code = 0x7F; p[0] = f->vector;
    } else {
        code = 0x1E; p[0] = nt_status(f->vector); p[1] = f->rip; p[2] = f->error;
    }
    kbugcheck(code, p, f, cr2);
}

static volatile int depth_limit = 1 << 30;
static int __attribute__((noinline)) recurse(int n) { volatile char pad[512]; pad[0] = (char)n; return n > depth_limit ? 0 : recurse(n + 1) + pad[0]; }

/* loos.bugcheck=<pf|ud|gp|manual>: deliberate crash for the boot tests */
void bugcheck_selftest(const char *v)
{
    if (!v) return;
    serial_puts("bugcheck: self-test "); serial_puts(v); serial_puts("\n");
    if (!strncmp(v, "pf", 2)) { volatile uint64_t *bad = (volatile uint64_t *)(uintptr_t)0xFFFF800000000000ull; (void)*bad; }
    if (!strncmp(v, "ud", 2)) __asm__ volatile("ud2");
    if (!strncmp(v, "stack", 5)) recurse(1);
    if (!strncmp(v, "gp", 2)) { uint64_t nc = 0x8000000000000000ull; __asm__ volatile("movq (%0), %%rax" : : "r"(nc) : "rax"); }
    uint64_t p[4] = { 0 };
    kbugcheck(0xE2, p, 0, 0);
}
