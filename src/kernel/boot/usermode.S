/* Ring-3 support: run_user() enters user mode with a full register frame and returns to its C caller when the user
 * program executes SYSCALL or raises an exception. Kernel and user run on different page tables (the user PML4 shares only
 * the kernel image entry), so every entry path switches CR3 back before touching kernel data.
 *
 * Per-CPU block (addressed through GS in kernel mode; IA32_KERNEL_GS_BASE points at it while user code runs):
 *   0 kernel rsp left by run_user   8 user rsp scratch   16 spare   24 kernel CR3   32 struct uframe *   40 processor number
 *   48 entry stack top   56 local APIC EOI register   64 what goes into CR3 on the way back from ring 3
 *
 * struct uframe (layout shared with crates/kffi/src/lin.rs): gpr[16] in x86 encoding order (rax rcx rdx rbx rsp rbp rsi rdi
 * r8-r15), vector, error, rip, cs, rflags, rsp, ss, cr3 (24 qwords), 1024-byte XSAVE (or FXSAVE) area at offset 192
 * (64-byte aligned). */
.text
/* uint64_t run_user(struct uframe *f, uint64_t how): returns the trap vector (0x100 = syscall). `how` is about the FPU state:
 * 1 = the registers hold it already, 2 = leave it in them afterwards (user_fpu_save gets it): the kernel does not use them. */
.global run_user
run_user:
    pushq %rbp; pushq %rbx; pushq %r12; pushq %r13; pushq %r14; pushq %r15; pushq %rsi
    cli                                 /* application processors run with interrupts on; from here to iretq an interrupt
                                         * would find the user's CR3 or GS. iretq turns them on again (user RFLAGS). */
    movq %rsp, %gs:0
    movq %rdi, %gs:32
    movq %cr3, %rax
    movq %rax, %gs:24
    testl $0xfff, 8*23(%rdi)            /* an address space with a tag of its own leaves the kernel's (0) in the TLB */
    jz 1f
    btsq $63, %rax
1:  movq %rax, %gs:64
    testl $1, %esi
    jnz 2f
    cmpb $0, user_xsave(%rip)
    je 1f
    movl user_xfeatures(%rip), %eax
    xorl %edx, %edx
    xrstor 192(%rdi)                    /* x87/SSE/AVX (lin.rs sanitises the header first) */
    jmp 2f
1:  fxrstor 192(%rdi)
2:
    pushq 8*22(%rdi)                    /* ss */
    pushq 8*21(%rdi)                    /* rsp */
    pushq 8*20(%rdi)                    /* rflags */
    pushq 8*19(%rdi)                    /* cs */
    pushq 8*18(%rdi)                    /* rip */
    movq 8*23(%rdi), %rax
    movq %rax, %cr3                     /* user address space */
    movq %rdi, %r15
    movq 0(%r15), %rax; movq 8(%r15), %rcx; movq 16(%r15), %rdx; movq 24(%r15), %rbx
    movq 40(%r15), %rbp; movq 48(%r15), %rsi; movq 56(%r15), %rdi
    movq 64(%r15), %r8; movq 72(%r15), %r9; movq 80(%r15), %r10; movq 88(%r15), %r11
    movq 96(%r15), %r12; movq 104(%r15), %r13; movq 112(%r15), %r14
    movq 120(%r15), %r15
    swapgs
    iretq

/* SYSCALL entry (IA32_LSTAR): builds the same frame the exception path produces. */
.global usys_entry
usys_entry:
    swapgs
    movq %rsp, %gs:8
    movq %gs:48, %rsp
    pushq $0x2b
    pushq %gs:8
    pushq %r11                          /* user rflags */
    pushq $0x33
    pushq %rcx                          /* user rip */
    pushq $0
    pushq $0x100
    jmp usave_gprs

/* SYSCALL in 32-bit code (IA32_CSTAR): there is no such call. */
.global usys_refuse
usys_refuse:
    movl $-38, %eax                     /* ENOSYS */
    sysretl

/* int $0x80: the system call of 32-bit code, which 64-bit code may use as well. */
.global ksys32_stub
ksys32_stub:
    pushq $0
    pushq $0x80
    jmp utrap_entry

/* Exception from ring 3 (from ktrap_common): the CPU already pushed ss/rsp/rflags/cs/rip on TSS.rsp0, the stub pushed
 * error code and vector. */
.global utrap_entry
utrap_entry:
    swapgs
usave_gprs:
    pushq %r15; pushq %r14; pushq %r13; pushq %r12; pushq %r11; pushq %r10; pushq %r9; pushq %r8
    pushq %rdi; pushq %rsi; pushq %rbp; pushq %rsp; pushq %rbx; pushq %rdx; pushq %rcx; pushq %rax
    cld
    movq %gs:32, %rdi
    movq %rdi, %r8
    movq %rsp, %rsi
    movl $23, %ecx
    rep movsq                           /* frame -> uframe */
    movq %gs:64, %rax
    movq %rax, %cr3                     /* back on the kernel address space */
    movq %gs:0, %rsp
    popq %rsi
    testl $2, %esi
    jnz 1f
    movq %r8, %rdi
    call user_fpu_save
1:  popq %r15; popq %r14; popq %r13; popq %r12; popq %rbx; popq %rbp
    movq 8*16(%r8), %rax                /* vector */
    ret

/* void user_fpu_save(struct uframe *f): the FPU registers into the frame. Changes rax and rdx only. */
.global user_fpu_save
user_fpu_save:
    cmpb $0, user_xsave(%rip)
    je 1f
    movl user_xfeatures(%rip), %eax
    xorl %edx, %edx
    xsave 192(%rdi)
    ret
1:  fxsave 192(%rdi)
    ret

/* Vector 0x20, the local-APIC timer that ends a user thread's slice (or another processor that wants this one out of
 * ring 3): from ring 3 it leaves run_user like an exception, and the runtime acknowledges it. In ring 0 the slice ended
 * while the kernel was serving the thread: the timer is set to come back shortly, so that a thread that then never traps
 * is still stopped. Whoever sleeps or starts a new slice sets or stops the timer itself. */
.global ktimer_stub
ktimer_stub:
    pushq $0
    pushq $0x20
    testb $3, 24(%rsp)
    jnz utrap_entry
    pushq %rax
    movq %gs:56, %rax                   /* EOI register, at 0xb0; the timer's initial count is at 0x380 */
    testq %rax, %rax
    jz 1f
    movl $5000, 0x2d0(%rax)
    movl $0, (%rax)
    pushq %rcx
    movq %gs:40, %rcx
    leaq user_timer_due(%rip), %rax
    movq $1, (%rax,%rcx,8)            /* long ago, but it runs */
    popq %rcx
1:  popq %rax
    addq $16, %rsp
    iretq

/* Vector 0x21: inter-processor wakeup. The sender only wants the receiver out of hlt; EOI and return. The
 * per-CPU LAPIC EOI register is at ucpu+56 (set by cpu.c). */
.global kipi_stub
kipi_stub:
    testb $3, 8(%rsp)                   /* interrupted ring 3? then GS/CR3 are the user's */
    jz 10f
    swapgs
    pushq %rax
    pushq %r11
    movq %cr3, %r11                     /* user address space: LAPIC is not mapped there */
    movq %gs:24, %rax                   /* kernel CR3 from the per-CPU block */
    movq %rax, %cr3
    movq %gs:56, %rax
    testq %rax, %rax
    jz 2f
    movl $0, (%rax)
2:  movq %r11, %cr3
    popq %r11
    popq %rax
    swapgs
    iretq
10: pushq %rax
    pushq %rdx
    movq %cr3, %rdx                   /* may be a user CR3 (run_user transition window): LAPIC needs kernel tables */
    movq %gs:24, %rax
    testq %rax, %rax
    jz 12f
    cmpq %rdx, %rax
    je 12f
    pushq %rdx                        /* save the interrupted CR3 */
    movq %rax, %cr3                   /* kernel tables */
    movq %gs:56, %rax
    testq %rax, %rax
    jz 11f
    movl $0, (%rax)
11: popq %rdx
    movq %rdx, %cr3                   /* restore the interrupted CR3 */
    popq %rdx
    popq %rax
    iretq
12: movq %gs:56, %rax
    testq %rax, %rax
    jz 3f
    movl $0, (%rax)
3:  popq %rdx
    popq %rax
    iretq

/* Vector 0x22: TLB shootdown (sender: smp_tlb_shootdown in crates/kffi/src/smp.rs).
 * Flushes [TLB_FROM, TLB_TO): invlpg per page up to 4096 pages, else one CR3 reload.
 * Writes the generation into this CPU's ack cell (ucpu+16, installed by ap_entry;
 * skipped while still zero during bring-up) and EOIs via ucpu+56.
 * Ring-3 delivery mirrors kipi_stub: GS/CR3 are the user's, so switch to the kernel
 * tables on the per-CPU entry stack, preserving the three registers the flush uses. */
.global ktlb_stub
ktlb_stub:
    testb $3, 8(%rsp)                   /* interrupted ring 3? CS at rsp+8 */
    jnz 1f
    pushq %rax
    pushq %rcx
    pushq %rdx
    movq %cr3, %rdx
    pushq %rdx                        /* saved current CR3 (may be a user CR3 in a transition window) */
    xorl %edx, %edx                     /* path flag: 0 = ring 0, no CR3 switch needed */
    movq %gs:24, %rax                   /* kernel CR3 */
    testq %rax, %rax
    jz 3f
    cmpq %rdx, %rax
    je 3f
    movq %rax, %cr3                     /* flush + EOI need the kernel tables (LAPIC mapped there) */
    movl $2, %edx                     /* path flag: 2 = restore saved CR3 on exit */
    jmp 3f
1:  swapgs
    /* The CPU already switched to the rsp0 stack and pushed the iretq frame there:
     * push/pop around it and iretq back to it — never switch stacks in this path. */
    pushq %rax
    pushq %rcx
    pushq %rdx
    movq %cr3, %rdx
    pushq %rdx                        /* user CR3, restored below */
    movq %gs:24, %rax
    movq %rax, %cr3                     /* kernel tables: globals + LAPIC reachable */
    movl $1, %edx                     /* path flag: 1 = ring 3 */
3:  movq TLB_FROM(%rip), %rax
    movq TLB_TO(%rip), %rcx
    subq %rax, %rcx
    shrq $12, %rcx                      /* pages in range */
    cmpq $4096, %rcx
    ja 4f                               /* wide range: full flush */
    testq %rcx, %rcx
    jz 5f
2:  invlpg (%rax)
    addq $4096, %rax
    decq %rcx
    jnz 2b
    jmp 5f
4:  movq %cr3, %rax
    movq %rax, %cr3                     /* reload flushes all non-global entries */
5:  movq %gs:16, %rax                   /* this CPU's ack cell */
    testq %rax, %rax
    jz 6f
    movq TLB_GEN(%rip), %rcx
    movq %rcx, (%rax)
6:  movq %gs:56, %rax                   /* LAPIC EOI register */
    testq %rax, %rax
    jz 7f
    movl $0, (%rax)
7:  testl %edx, %edx
    jnz 8f
    popq %rdx                           /* saved CR3 (unchanged) */
    popq %rdx
    popq %rcx
    popq %rax
    iretq
8:  cmpl $2, %edx
    jne 10f
    popq %rdx                           /* CR3 saved in the ring-0 transition window */
    movq %rdx, %cr3
    popq %rdx
    popq %rcx
    popq %rax
    iretq
10: popq %rdx                           /* user CR3 (ring-3 delivery) */
    movq %rdx, %cr3
    popq %rdx
    popq %rcx
    popq %rax                           /* rsp is back at the CPU-pushed frame on the rsp0 stack */
    swapgs
    iretq

/* Lines 1 (keyboard), 4 (serial port) and 12 (mouse) of the 8259s, which only the boot processor gets: note it for irq.rs
 * and acknowledge. In ring 0 it has ended a hlt; from ring 3 it leaves run_user like the end of a time slice, because the
 * main loop is wanted. */
.macro IRQ line
.global kirq\line\()_stub
kirq\line\()_stub:
    lock orl $(1 << \line), kirq_seen(%rip)
    pushq %rax
    movb $0x20, %al
.if \line >= 8
    outb %al, $0xa0
.endif
    outb %al, $0x20
    popq %rax
    testb $3, 8(%rsp)
    jnz 1f
    iretq
1:  pushq $0
    pushq $0x20
    jmp utrap_entry
.endm
IRQ 1
IRQ 4
IRQ 12

/* Every other vector >= 0x20: spurious APIC interrupts (0xff, no EOI) and masked 8259 lines. */
.global kignore_stub
kignore_stub:
    iretq

.section .bss
.balign 16
.global ucpu
ucpu:   .skip 80
.global kirq_seen
kirq_seen: .skip 4
.balign 4096
utrap_stack:    .skip 8192
.global utrap_stack_end
utrap_stack_end:
