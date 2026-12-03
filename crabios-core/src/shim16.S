/*
 * crabios 16-bit real-mode BIOS shim (installed at 0xF000:0x0000 = 0xF0000).
 *
 * - INT 08h (timer), INT 11h and INT 12h run directly in real mode.
 * - Hardware IRQ vectors without a BIOS service acknowledge the 8259 PIC.
 * - All other BIOS services (INT 09h, 10h, 13h, 15h, 16h, 19h, 1Ah) push a
 *   `Bregs` frame onto the *caller's* stack, switch to 64-bit long mode,
 *   call Rust `crabios_dispatch(&mut Bregs)` and return to real mode. The
 *   frame lives on the caller's stack, so nested calls (e.g. from a hooked
 *   INT 1Ch while a blocking call yields) each get their own frame. The single
 *   64-bit dispatch stack is never re-entered because interrupts stay disabled
 *   for the whole time the CPU is outside real mode.
 * - A handler may set `Bregs.resume`; the shim then returns to real mode,
 *   briefly enables interrupts (so the timer and other IRQs are serviced),
 *   and re-dispatches the call with the same frame. Blocking services such as
 *   INT 16h AH=00h use this instead of spinning with interrupts disabled.
 * - The caller's fast-A20 state is saved on entry and restored on exit.
 * - `boot_16_entry` transitions from 64-bit Rust to real mode and jumps to
 *   0x0000:0x7C00 with DL = boot drive.
 */

.equ FSEG_BASE,   0xF0000
.equ PIC1_CMD,    0x20
.equ PIC2_CMD,    0xA0
.equ PIC_EOI,     0x20
.equ PIC_READ_ISR, 0x0B

/* Bregs offsets (must match `crabios-core/src/bregs.rs`) */
.equ BR_A20,      0x00
.equ BR_RESUME,   0x02

.section .shim16.header, "ax"
.code16

/* Header at 0xF000:0x0000 (patched by crabios-core at install time) */
shim_header:
hdr_cr3:          .quad 0               /* +0x00: 64-bit PML4 physical addr (<4G) */
hdr_dispatch_fn:  .quad 0               /* +0x08: extern "C" fn(&mut Bregs) */
hdr_stack_top:    .quad 0               /* +0x10: 64-bit stack top */
                  .word 0, 0, 0         /* +0x18: padding */
hdr_idtr:         .word 0               /* +0x1E: 64-bit IDT limit */
                  .quad 0               /* +0x20: 64-bit IDT base */
hdr_int08:        .word entry_int08     /* +0x28 */
hdr_int09:        .word entry_int09     /* +0x2A */
hdr_int10:        .word entry_int10     /* +0x2C */
hdr_int11:        .word entry_int11     /* +0x2E */
hdr_int12:        .word entry_int12     /* +0x30 */
hdr_int13:        .word entry_int13     /* +0x32 */
hdr_int15:        .word entry_int15     /* +0x34 */
hdr_int16:        .word entry_int16     /* +0x36 */
hdr_int19:        .word entry_int19     /* +0x38 */
hdr_int1a:        .word entry_int1a     /* +0x3A */
hdr_iret:         .word entry_iret      /* +0x3C */
hdr_irq_master:   .word entry_irq_master /* +0x3E: IRQ 2..6 */
hdr_irq7:         .word entry_irq7      /* +0x40 */
hdr_irq_slave:    .word entry_irq_slave /* +0x42: IRQ 8..14 */
hdr_irq15:        .word entry_irq15     /* +0x44 */
hdr_boot16:       .word boot_16_entry   /* +0x46 */

.text
.code16

/* =========================================================================
 * Real-mode-only handlers (no mode switch)
 * ========================================================================= */

/* Default handler for software interrupts without a BIOS service */
entry_iret:
    iret

/* INT 08h (IRQ0): BDA tick counter with midnight rollover, INT 1Ch chain, EOI */
entry_int08:
    pushw %ax
    pushw %ds
    movw $0x0040, %ax
    movw %ax, %ds
    addl $1, 0x006C
    cmpl $0x001800B0, 0x006C            /* ticks per day */
    jb 1f
    movl $0, 0x006C
    incb 0x0070                         /* midnight-passed flag */
1:
    int $0x1C                           /* user timer hook */
    movb $PIC_EOI, %al
    outb %al, $PIC1_CMD
    popw %ds
    popw %ax
    iret

/* IRQ 2..6 without a BIOS service: acknowledge the master PIC */
entry_irq_master:
    pushw %ax
    movb $PIC_EOI, %al
    outb %al, $PIC1_CMD
    popw %ax
    iret

/* IRQ 7: only acknowledge real (non-spurious) interrupts */
entry_irq7:
    pushw %ax
    movb $PIC_READ_ISR, %al
    outb %al, $PIC1_CMD
    inb $PIC1_CMD, %al
    testb $0x80, %al
    jz 1f
    movb $PIC_EOI, %al
    outb %al, $PIC1_CMD
1:
    popw %ax
    iret

/* IRQ 8..14 without a BIOS service: acknowledge both PICs */
entry_irq_slave:
    pushw %ax
    movb $PIC_EOI, %al
    outb %al, $PIC2_CMD
    outb %al, $PIC1_CMD
    popw %ax
    iret

/* IRQ 15: a spurious slave IRQ still needs an EOI for the master cascade */
entry_irq15:
    pushw %ax
    movb $PIC_READ_ISR, %al
    outb %al, $PIC2_CMD
    inb $PIC2_CMD, %al
    testb $0x80, %al
    jz 1f
    movb $PIC_EOI, %al
    outb %al, $PIC2_CMD
1:
    movb $PIC_EOI, %al
    outb %al, $PIC1_CMD
    popw %ax
    iret

/* INT 11h: Equipment list from BDA 0x0040:0x0010 */
entry_int11:
    pushw %ds
    movw $0x0040, %ax
    movw %ax, %ds
    movw 0x0010, %ax
    popw %ds
    iret

/* INT 12h: Conventional memory size (KiB) from BDA 0x0040:0x0013 */
entry_int12:
    pushw %ds
    movw $0x0040, %ax
    movw %ax, %ds
    movw 0x0013, %ax
    popw %ds
    iret

/* =========================================================================
 * Trampolined entry stubs
 * ========================================================================= */

.macro INT_STUB name, vec
\name:
    pushw $\vec
    jmp common_int
.endm

INT_STUB entry_int09, 0x09
INT_STUB entry_int10, 0x10
INT_STUB entry_int13, 0x13
INT_STUB entry_int15, 0x15
INT_STUB entry_int16, 0x16
INT_STUB entry_int19, 0x19
INT_STUB entry_int1a, 0x1A

/* =========================================================================
 * Common 16-bit -> 64-bit -> 16-bit trampoline
 *
 * Stack on entry: vector, IP, CS, FLAGS. After the pushes below SS:SP points
 * at a complete `Bregs`.
 * ========================================================================= */
common_int:
    cli
    pushw %gs
    pushw %fs
    pushw %es
    pushw %ds
    pushl %ebp
    pushl %edi
    pushl %esi
    pushl %edx
    pushl %ecx
    pushl %ebx
    pushl %eax
    pushw $0                            /* Bregs.resume */

    /* Bregs.a20 = 2 if A20 is effectively enabled (by the keyboard
     * controller or port 0x92), 0 if address bit 20 wraps. Port 0x92 alone
     * cannot tell: it only reflects the fast-A20 gate. Probe by inverting
     * the IVT byte at 0000:0000 and reading its alias at FFFF:0010
     * (interrupts are disabled; DS/ES were saved above). */
    xorw %ax, %ax
    movw %ax, %ds
    decw %ax
    movw %ax, %es
    movb 0x0000, %al
    cmpb %es:0x0010, %al
    jne 1f                              /* bytes differ -> A20 is enabled */
    movb %al, %ah
    notb %al
    movb %al, 0x0000
    cmpb %es:0x0010, %al
    movb %ah, 0x0000
1:
    movw $2, %ax                        /* mov leaves the flags intact */
    jne 2f
    xorw %ax, %ax
2:
    pushw %ax                           /* Bregs.a20 */

redispatch:
    cld

    /* ESI = linear address of Bregs, EBP = caller SS:SP (both survive the
     * mode switches; EBP is callee-saved in the 64-bit ABI). */
    movw %ss, %ax
    movzwl %ax, %esi
    shll $4, %esi
    movzwl %sp, %eax
    addl %eax, %esi
    movw %ss, %bp
    shll $16, %ebp
    movw %sp, %bp

    /* Enable A20 via port 0x92 (never set bit 0, which resets the CPU) */
    inb $0x92, %al
    orb $0x02, %al
    andb $0xFE, %al
    outb %al, $0x92

    /* Load GDT (32-bit base) and enter 32-bit protected mode */
    lgdtl %cs:shim_gdt_ptr32
    movl %cr0, %eax
    orl $0x00000001, %eax
    movl %eax, %cr0
    ljmpl $0x08, $(FSEG_BASE + pm32_entry)

.code32
pm32_entry:
    movw $0x10, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %fs
    movw %ax, %gs
    movw %ax, %ss

    /* Enable PAE */
    movl %cr4, %eax
    orl $0x20, %eax
    movl %eax, %cr4

    /* Load 64-bit PML4 from header */
    movl (FSEG_BASE + hdr_cr3), %eax
    movl %eax, %cr3

    /* Enable long mode (EFER.LME) */
    movl $0xC0000080, %ecx
    rdmsr
    orl $0x00000100, %eax
    wrmsr

    /* Enable paging (CR0.PG) */
    movl %cr0, %eax
    orl $0x80000000, %eax
    movl %eax, %cr0

    ljmpl $0x18, $(FSEG_BASE + lm64_entry)

.code64
lm64_entry:
    movw $0x10, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %fs
    movw %ax, %gs
    movw %ax, %ss

    /* 64-bit IDT so CPU exceptions are reported instead of triple-faulting */
    lidt (FSEG_BASE + hdr_idtr)

    /* Switch to the 64-bit dispatch stack */
    movq (FSEG_BASE + hdr_stack_top), %rsp
    andq $-16, %rsp

    movl %esi, %ebx                     /* RBX = &Bregs (callee-saved) */
    movl %ebp, %ebp                     /* zero-extend caller SS:SP */
    movl %ebx, %edi                     /* arg0 = &mut Bregs */
    movq (FSEG_BASE + hdr_dispatch_fn), %rax
    callq *%rax

    /* Return from 64-bit to 32-bit compatibility mode */
    cli
    pushq $0x08
    pushq $(FSEG_BASE + compat32_exit)
    lretq

.code32
compat32_exit:
    /* Disable paging */
    movl %cr0, %eax
    andl $0x7FFFFFFF, %eax
    movl %eax, %cr0

    /* Disable long mode (EFER.LME = 0) */
    movl $0xC0000080, %ecx
    rdmsr
    andl $0xFFFFFEFF, %eax
    wrmsr

    /* Load 16-bit protected-mode data segments (64 KiB limit) */
    movw $0x28, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %fs
    movw %ax, %gs
    movw %ax, %ss

    /* Jump to 16-bit PM code segment (selector 0x20, base 0xF0000) */
    ljmpl $0x20, $pm16_exit

.code16
pm16_exit:
    /* Leave protected mode */
    movl %cr0, %eax
    andl $0xFFFFFFFE, %eax
    movl %eax, %cr0
    ljmpw $0xF000, $rm16_exit

rm16_exit:
    lidtl %cs:rmode_idt_ptr

    /* Back onto the caller's stack: SS:SP -> Bregs */
    movl %ebp, %eax
    shrl $16, %eax
    movw %ax, %ss
    movw %bp, %sp
    movw %sp, %bp

    cmpw $0, BR_RESUME(%bp)
    jne yield

    /* Restore the caller's A20 state: the entry path enabled fast A20, so
     * only a caller that had A20 disabled needs it cleared again. */
    cmpw $0, BR_A20(%bp)
    jne 1f
    inb $0x92, %al
    andb $0xFC, %al
    outb %al, $0x92
1:

    addw $4, %sp                        /* a20, resume */
    popl %eax
    popl %ebx
    popl %ecx
    popl %edx
    popl %esi
    popl %edi
    popl %ebp
    popw %ds
    popw %es
    popw %fs
    popw %gs
    addw $2, %sp                        /* vector */
    iret

yield:
    /* Service pending real-mode interrupts, then call the handler again. */
    movw $0, BR_RESUME(%bp)
    sti
    nop
    nop
    cli
    jmp redispatch

/* =========================================================================
 * 64-bit Rust -> 16-bit real mode boot handoff (0x0000:0x7C00)
 * Called as: extern "C" fn(boot_drive: u8) -> !
 * ========================================================================= */
.code64
boot_16_entry:
    cli
    movzbl %dil, %edi                   /* boot drive survives the mode switches */

    lgdt (FSEG_BASE + shim_gdt_ptr64)

    /* Drop to 32-bit compatibility mode */
    pushq $0x08
    pushq $(FSEG_BASE + boot_compat32)
    lretq

.code32
boot_compat32:
    movl %cr0, %eax
    andl $0x7FFFFFFF, %eax
    movl %eax, %cr0

    movl $0xC0000080, %ecx
    rdmsr
    andl $0xFFFFFEFF, %eax
    wrmsr

    movw $0x28, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %fs
    movw %ax, %gs
    movw %ax, %ss

    ljmpl $0x20, $boot_pm16

.code16
boot_pm16:
    movl %cr0, %eax
    andl $0xFFFFFFFE, %eax
    movl %eax, %cr0
    ljmpw $0xF000, $boot_rm16

boot_rm16:
    lidtl %cs:rmode_idt_ptr

    /* Standard MBR boot environment: segments = 0, SP = 0x7C00, DL = drive */
    movw %di, %dx
    xorw %ax, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %fs
    movw %ax, %gs
    movw %ax, %ss
    movw $0x7C00, %sp
    xorw %bx, %bx
    xorw %cx, %cx
    xorw %si, %si
    xorw %di, %di
    xorw %bp, %bp

    sti
    ljmpw $0x0000, $0x7C00

/* =========================================================================
 * GDT and real-mode IDT descriptors
 *
 * The 64-bit Rust code uses the same layout (`crabios_core::cpu`), so the
 * IDT gates' code selector (0x18) is valid in both GDT copies.
 * ========================================================================= */
.align 8
shim_gdt:
    .quad 0x0000000000000000    /* 0x00: Null */
    .quad 0x00CF9A000000FFFF    /* 0x08: 32-bit flat code */
    .quad 0x00CF92000000FFFF    /* 0x10: 32/64-bit flat data */
    .quad 0x00AF9A000000FFFF    /* 0x18: 64-bit long-mode code */
    .quad 0x00009A0F0000FFFF    /* 0x20: 16-bit PM code (base 0xF0000, limit 64K) */
    .quad 0x000092000000FFFF    /* 0x28: 16-bit PM data (base 0x00000, limit 64K) */
shim_gdt_end:

shim_gdt_ptr32:
    .word shim_gdt_end - shim_gdt - 1
    .long FSEG_BASE + shim_gdt

shim_gdt_ptr64:
    .word shim_gdt_end - shim_gdt - 1
    .quad FSEG_BASE + shim_gdt

rmode_idt_ptr:
    .word 0x03FF
    .long 0x00000000
