/* Ring-3 bring-up: SYSCALL MSRs, per-CPU block, x87/SSE/AVX for user code (XSAVE), and the local-APIC one-shot timer
 * that preempts user threads. The run loop lives in crates/modules/linux. */
#include "kernel.h"

extern char ucpu[], utrap_stack_end[];
extern void usys_entry(void), usys_refuse(void);

uint64_t user_trap_stack_top(void) { return (uint64_t)(uintptr_t)utrap_stack_end; }

#define MSR_EFER 0xC0000080u
#define MSR_STAR 0xC0000081u
#define MSR_LSTAR 0xC0000082u
#define MSR_CSTAR 0xC0000083u
#define MSR_SYSENTER_CS 0x174u
#define MSR_FMASK 0xC0000084u
#define MSR_GS_BASE 0xC0000101u
#define MSR_KGS_BASE 0xC0000102u

/* XSAVE state for user code: x87 | SSE | AVX when the CPU has them, as Linux enables (programs check CPUID.OSXSAVE and
 * XGETBV before taking their AVX/AVX2 paths: glibc's string functions, Skia, llvmpipe, media codecs). AVX-512 and AMX
 * stay off: their state does not fit the fixed save area (crates/loos-lin FX_SIZE). usermode.S reads both variables. */
uint8_t user_xsave;
uint32_t user_xfeatures = 3, user_xsize = 512;

static void xsave_init(uint64_t cr4)
{
    if (!user_xsave) {
    uint32_t a = 1, b, c, d;
    __asm__ volatile("cpuid" : "+a"(a), "=b"(b), "=c"(c), "=d"(d));
    if (!(c & (1u << 26))) return;                                 /* no XSAVE: FXSAVE, SSE only */
    uint32_t features = 3 | ((c & (1u << 28)) ? 4 : 0);            /* x87, SSE, AVX */
    __asm__ volatile("movq %0, %%cr4" : : "r"(cr4 | (1ull << 18)));   /* OSXSAVE */
    __asm__ volatile("xsetbv" : : "c"(0), "a"(features), "d"(0));
    a = 0xd; c = 0;
    __asm__ volatile("cpuid" : "+a"(a), "=b"(b), "+c"(c), "=d"(d));   /* ebx: save area size for the enabled features */
    if (b > 1024) {                                                /* does not fit: plain SSE */
        __asm__ volatile("xsetbv" : : "c"(0), "a"(3), "d"(0));
        __asm__ volatile("movq %0, %%cr4" : : "r"(cr4));
        return;
    }
    user_xfeatures = features;
    user_xsize = b;
    user_xsave = 1;
    }
    if (user_xsave) {
        __asm__ volatile("movq %0, %%cr4" : : "r"(cr4 | (1ull << 18)));   /* OSXSAVE on this CPU */
        __asm__ volatile("xsetbv" : : "c"(0), "a"(user_xfeatures), "d"(0));
    }
}
/* Address spaces with a number in the low bits of CR3 (PCID) keep their translations in the TLB while another is in use:
 * without that every system call begins and ends with an empty one. All processors have it, or it is not used. */
static int tags, untagged;
static void tags_init(void)
{
    uint32_t a = 1, b, c, d;
    uint64_t cr3, cr4;
    __asm__ volatile("cpuid" : "+a"(a), "=b"(b), "=c"(c), "=d"(d));
    __asm__ volatile("movq %%cr3, %0" : "=r"(cr3));
    if (!(c & (1u << 17)) || (cr3 & 0xfff)) { untagged = 1; return; }
    __asm__ volatile("movq %%cr4, %0" : "=r"(cr4));
    __asm__ volatile("movq %0, %%cr4" : : "r"(cr4 | (1ull << 17)));   /* PCIDE */
    tags = 1;
}
int user_tags(void) { return tags && !untagged; }

uint32_t user_xstate_features(void) { return user_xsave ? user_xfeatures : 0; }
uint32_t user_xstate_size(void) { return user_xsize; }

/* Local-APIC one-shot timer on vector 0x20: arming it before entering ring 3 (with IF set in the user's RFLAGS) ends a
 * thread's time slice even when it never makes a system call, as Linux's scheduler tick does. The kernel itself runs
 * with interrupts off; ktimer_stub (usermode.S) acknowledges a stray delivery there through lapic_eoi. */
static volatile uint32_t *timers[SMP_MAX_CPUS];
static uint32_t timer_per_ms;
/* When a processor's timer goes off, on the microsecond clock; 0 if it does not run. In a virtual machine each access to it
 * takes longer than a system call. */
uint64_t user_timer_due[SMP_MAX_CPUS];
volatile uint32_t *lapic_eoi;

/* Program one CPU's local APIC for the user slice timer. The 8259s are already masked by the BSP. */
static void timer_base(uint32_t cpu)
{
    if (cpu >= SMP_MAX_CPUS || timers[cpu]) return;
    uint64_t base = rdmsr(0x1b);
    if (!(base & (1 << 11)) || (base & (1 << 10))) { serial_puts("user: local APIC not in xAPIC mode, no preemption\n"); return; }
    volatile uint32_t *l = (volatile uint32_t *)(uintptr_t)(base & 0x000ffffffffff000ull);
    l[0xf0 / 4] = (l[0xf0 / 4] & ~0xffu) | 0x1ff;                   /* software enable, spurious vector 0xff */
    l[0x3e0 / 4] = 3;                                               /* divide by 16 */
    l[0x320 / 4] = 0x20;                                            /* one-shot, vector 0x20, unmasked */
    timers[cpu] = l;
    if (cpu == 0) lapic_eoi = &l[0xb0 / 4];
    uint64_t *blk = cpu == 0 ? (uint64_t *)ucpu : (uint64_t *)cpu_locals[cpu].ucpu;
    blk[7] = (uint64_t)(uintptr_t)&l[0xb0 / 4];
}

static void timer_init(void)
{
    if (timers[0]) return;
    lapic_use_xapic();
    outb(0x20, 0x11); outb(0xa0, 0x11); outb(0x21, 0x30); outb(0xa1, 0x38); outb(0x21, 4); outb(0xa1, 2);
    outb(0x21, 1); outb(0xa1, 1); outb(0x21, 0xff); outb(0xa1, 0xff);
    timer_base(0);
    volatile uint32_t *l = timers[0];
    if (!l) return;
    l[0x380 / 4] = 0xffffffffu;
    udelay(10000);
    uint32_t left = l[0x390 / 4];
    l[0x380 / 4] = 0;
    timer_per_ms = (0xffffffffu - left) / 10;
    if (!timer_per_ms) { serial_puts("user: APIC timer does not count, no preemption\n"); return; }
}

/* Lets a line of the 8259s through to the boot CPU, on vector 0x30 + line. 0 without a local APIC to pass it on. */
int pic_listen(uint32_t line)
{
    timer_init();
    volatile uint32_t *l = timers[0];
    if (!l || line > 15) return 0;
    l[0x350 / 4] = 0x700;                                           /* LINT0: the 8259s' interrupts */
    if (line >= 8) { outb(0xa1, inb(0xa1) & ~(1u << (line - 8))); line = 2; }
    outb(0x21, inb(0x21) & ~(1u << line));
    return 1;
}

/* Halt the boot CPU for at most `us` microseconds. The APIC one-shot (or any IPI) ends the wait; the kernel otherwise
 * keeps interrupts off, so they are only open around the hlt. Without a usable timer this stays a busy pause. */
void cpu_idle_us(uint32_t us)
{
    static int ready;
    if (!ready) { user_init(); ready = 1; }                     /* IDT stubs need the GS block and the masked 8259s */
    if (!timers[0] || !timer_per_ms) { __asm__ volatile("pause"); return; }
    user_timer_arm(us);
    __asm__ volatile("sti; hlt; cli" ::: "memory");             /* sti's shadow: a tick that is already due still wakes hlt */
    user_timer_stop();
}

int user_timer_ok(void) { return timers[0] != 0; }
int user_timer_ok_cpu(uint32_t cpu) { return cpu < SMP_MAX_CPUS && timers[cpu] != 0; }

/* Start a slice of `us` microseconds, at most: a timer that goes off before its end is as good, whoever set it. A tick that expired while the kernel ran (pending in the IRR) is taken here, with
 * the kernel's own handler, instead of cutting the new slice short. */
void user_timer_arm_cpu(uint32_t cpu, uint32_t us)
{
    if (cpu >= SMP_MAX_CPUS) return;
    volatile uint32_t *tl = timers[cpu];
    if (!tl) return;
    uint64_t now = time_us(), due = user_timer_due[cpu];
    if (due > now && due <= now + us) return;
    if (due) {
        tl[0x380 / 4] = 0;
        uint64_t flags;
        __asm__ volatile("pushfq; popq %0" : "=r"(flags));
        if (!(flags & 0x200) && (tl[0x210 / 4] & 1)) __asm__ volatile("sti; nop; cli" ::: "memory");   /* IRR bit 0x20 */
    }
    user_timer_due[cpu] = now + us;
    uint64_t n = (uint64_t)timer_per_ms * us / 1000;
    tl[0x380 / 4] = n ? (n > 0xffffffffu ? 0xffffffffu : (uint32_t)n) : 1;
}
void user_timer_stop_cpu(uint32_t cpu) {
    if (cpu >= SMP_MAX_CPUS || !timers[cpu] || !user_timer_due[cpu]) return;
    user_timer_due[cpu] = 0;
    timers[cpu][0x380 / 4] = 0;
}
void user_timer_eoi_cpu(uint32_t cpu)
{
    if (cpu >= SMP_MAX_CPUS || !timers[cpu]) return;
    timers[cpu][0xb0 / 4] = 0;
    if (time_us() + 100 >= user_timer_due[cpu]) user_timer_due[cpu] = 0;   /* it was the timer, not another processor */
}
void user_timer_arm(uint32_t us) { user_timer_arm_cpu(0, us); }
void user_timer_stop(void) { user_timer_stop_cpu(0); }
void user_timer_eoi(void) { user_timer_eoi_cpu(0); }

/* Where the SYSCALL instruction goes. 32-bit code has int 0x80 instead: what else could bring it into the kernel is closed
 * (SYSCALL works there on AMD processors, SYSENTER on Intel's). */
static void syscall_init(void)
{
    wrmsr(MSR_STAR, (0x23ull << 48) | (0x08ull << 32));           /* sysret: 32-bit CS=0x23, SS=0x2b, CS=0x33; syscall: CS=0x08 */
    wrmsr(MSR_LSTAR, (uint64_t)(uintptr_t)usys_entry);
    wrmsr(MSR_CSTAR, (uint64_t)(uintptr_t)usys_refuse);
    wrmsr(MSR_SYSENTER_CS, 0);
}

void user_init(void)
{
    uint64_t cr0, cr4, cr3;
    __asm__ volatile("movq %%cr0, %0" : "=r"(cr0));
    cr0 = (cr0 & ~4ull) | 2ull;                                   /* EM=0, MP=1: SSE/x87 usable by user code */
    __asm__ volatile("movq %0, %%cr0" : : "r"(cr0));
    __asm__ volatile("movq %%cr4, %0" : "=r"(cr4));
    cr4 |= (1ull << 9) | (1ull << 10);                            /* OSFXSR, OSXMMEXCPT */
    __asm__ volatile("movq %0, %%cr4" : : "r"(cr4));
    xsave_init(cr4);
    tags_init();
    timer_init();
    __asm__ volatile("movq %%cr3, %0" : "=r"(cr3));
    ((uint64_t *)ucpu)[3] = cr3;
    ((uint64_t *)ucpu)[6] = user_trap_stack_top();
    wrmsr(MSR_EFER, rdmsr(MSR_EFER) | 1);                         /* SCE */
    syscall_init();
    wrmsr(MSR_FMASK, 0x4700);                                     /* clear IF, DF, TF, NT on entry */
    wrmsr(MSR_GS_BASE, (uint64_t)(uintptr_t)ucpu);                /* kernel mode GS -> per-CPU block */
    wrmsr(MSR_KGS_BASE, 0);                                       /* user GS (swapped in by swapgs) */
}

/* Ring-3 entry state for an application processor: same SYSCALL MSRs and per-CPU timer as the BSP. */
void user_init_ap(uint32_t cpu)
{
    if (cpu == 0 || cpu >= SMP_MAX_CPUS) return;
    uint64_t cr0, cr4;
    __asm__ volatile("movq %%cr0, %0" : "=r"(cr0));
    cr0 = (cr0 & ~4ull) | 2ull;
    __asm__ volatile("movq %0, %%cr0" : : "r"(cr0));
    __asm__ volatile("movq %%cr4, %0" : "=r"(cr4));
    cr4 |= (1ull << 9) | (1ull << 10);
    __asm__ volatile("movq %0, %%cr4" : : "r"(cr4));
    xsave_init(cr4);
    tags_init();
    timer_base(cpu);
    wrmsr(MSR_EFER, rdmsr(MSR_EFER) | 1);                         /* SCE */
    syscall_init();
    wrmsr(MSR_FMASK, 0x4700);
    wrmsr(MSR_GS_BASE, (uint64_t)(uintptr_t)cpu_locals[cpu].ucpu);
    wrmsr(MSR_KGS_BASE, 0);
}
