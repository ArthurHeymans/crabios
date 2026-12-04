/*
 * crabios 16-bit real-mode BIOS shim (installed at 0xF000:0x0000 = 0xF0000).
 *
 * - INT 08h (timer), INT 11h and INT 12h run directly in real mode.
 * - Hardware IRQ vectors without a BIOS service acknowledge the 8259 PIC.
 * - All other BIOS services (INT 09h, 10h, 13h, 15h, 16h, 19h, 1Ah) push a
 *   `Bregs` frame onto the *caller's* stack, switch to protected/long mode,
 *   call the Rust dispatcher and return to real mode. The
 *   frame lives on the caller's stack, so nested calls (e.g. from a hooked
 *   INT 1Ch while a blocking call yields) each get their own frame. The single
 *   Rust dispatch stack is never re-entered because interrupts stay disabled
 *   for the whole time the CPU is outside real mode.
 * - A handler may set `Bregs.resume`; the shim then returns to real mode,
 *   briefly enables interrupts (so the timer and other IRQs are serviced),
 *   and re-dispatches the call with the same frame. Blocking services such as
 *   INT 16h AH=00h use this instead of spinning with interrupts disabled.
 * - The caller's fast-A20 state is saved on entry and restored on exit.
 * - `boot_16_entry` transitions from Rust to real mode and jumps to
 *   0x0000:0x7C00 with DL = boot drive.
 */

.equ FSEG_BASE,        0xF0000
.equ CMOS_INDEX,       0x70
.equ CMOS_DATA,        0x71
/* Read-only RTC Status Register D (no side effects on port 0x71 read,
 * unlike Status Register C which would clear pending RTC interrupt flags). */
.equ CMOS_SAFE_REG,    0x0D
.equ PIC1_CMD,         0x20
.equ PIC2_CMD,         0xA0
.equ PIC_EOI,          0x20
.equ PIC_READ_ISR,     0x0B

/* Bregs offsets (must match `crabios-core/src/bregs.rs`) */
.equ BR_A20,           0x00
.equ BR_RESUME,        0x02
.equ BR_SIZE,          0x30

/* Staging slot reserved at `hdr_stack_top - STAGE_SIZE` inside crabios's own
 * E820-reserved `.bss` dispatch stack (16-byte aligned, immune to DOS moving
 * the EBDA and protected from INT 13h buffer overlap). */
.equ STAGE_SIZE,       0x40
.equ STAGE_NMI_SAVED,  BR_SIZE
.equ STAGE_DISPATCHING, (BR_SIZE + 1)

.section .shim16.header, "ax"
.code16

/* Header at 0xF000:0x0000 (patched by crabios-core at install time).
 * The 32-bit build uses the low dword of the pointer slots and omits CR3. */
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
 * Common 16-bit -> Rust -> 16-bit trampoline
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

/* Keep the chipset NMI gated until the destination IDT and stack are valid.
 * BL keeps only the previous NMI-disable bit (bit 7) on platforms with port
 * 0x70 readback; a write-only port (0xFF) defaults to NMI enabled (0).
 * Always select CMOS_SAFE_REG (0x0D) and pair every write to CMOS_INDEX (0x70)
 * with a dummy read of CMOS_DATA (0x71) so the RTC is never left pending and
 * Status Register C (0x0C) is never cleared. */
.macro MASK_NMI
    inb $CMOS_INDEX, %al
    cmpb $0xFF, %al
    jne 1f
    xorb %al, %al
1:
    andb $0x80, %al
    movb %al, %bl
    movb $(0x80 | CMOS_SAFE_REG), %al
    outb %al, $CMOS_INDEX
    inb $CMOS_DATA, %al
.endm

.macro RESTORE_NMI
    movb %bl, %al
    andb $0x80, %al
    orb $CMOS_SAFE_REG, %al
    outb %al, $CMOS_INDEX
    inb $CMOS_DATA, %al
.endm

redispatch:
    cld

    /* Preserve full ESP in EBP, caller SS in high half of EBX, caller A20-off
     * flag in bit 8 of EBX (BH bit 0), and NMI-disable bit in BL. Both EBP
     * and EBX are callee-saved in both Rust ABIs. */
    movl %esp, %ebp
    movw %ss, %bx
    shll $16, %ebx
    /* Read low byte of BR_A20 before changing A20 (1-byte access never faults
     * even if SP == 0xFFFF). */
    movw %sp, %si
    cmpb $0, %ss:(%si)
    jne 1f
    orb $0x01, %bh
1:
    MASK_NMI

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

    /* Stage Bregs into reserved space at the top of the dispatch stack
     * (hdr_stack_top - STAGE_SIZE). Real-mode stack offsets wrap at 64 KiB,
     * and if the caller had A20 disabled its pushes aliased bit 20 to 0. */
    movl (FSEG_BASE + hdr_stack_top), %edi
    subl $STAGE_SIZE, %edi
    movl %ebx, %esi
    shrl $16, %esi
    shll $4, %esi                       /* ESI = caller SS << 4 */
    movzwl %bp, %edx                    /* EDX = caller SP (16-bit) */
    xorl %ecx, %ecx
1:
    leal (%edx, %ecx), %eax
    movzwl %ax, %eax                    /* 16-bit offset wrap */
    addl %esi, %eax
    testb $0x01, %bh
    jz 2f
    andl $~0x00100000, %eax             /* caller had A20 disabled */
2:
    movb (%eax), %al
    movb %al, (%edi, %ecx)
    incl %ecx
    cmpl $BR_SIZE, %ecx
    jl 1b

    movb %bl, STAGE_NMI_SAVED(%edi)
    movb $1, STAGE_DISPATCHING(%edi)

.if RUST64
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

    /* Switch to the 64-bit dispatch stack (below the 64-byte staging slot) */
    movq (FSEG_BASE + hdr_stack_top), %rsp
    subq $STAGE_SIZE, %rsp
    movq %rsp, %rdi                     /* arg0 = &mut Bregs */
    movq (FSEG_BASE + hdr_dispatch_fn), %rax
    callq *%rax
    cli

    /* Return from 64-bit to 32-bit compatibility mode */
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

.else
    /* Flat 32-bit protected mode, no paging. ESP is 16-byte aligned
     * immediately before the cdecl call. */
    movl %edi, %esp
    lidt (FSEG_BASE + hdr_idtr)
    subl $12, %esp
    pushl %edi                          /* arg0 = &mut Bregs */
    call *(FSEG_BASE + hdr_dispatch_fn)
    cli
.endif

    /* Copy updated Bregs back to the caller's real-mode stack (honoring
     * 16-bit wrapping and the caller's original A20 state), then clear the
     * active-dispatch flag before leaving protected mode. */
    movl (FSEG_BASE + hdr_stack_top), %edi
    subl $STAGE_SIZE, %edi
    movl %ebx, %esi
    shrl $16, %esi
    shll $4, %esi
    movzwl %bp, %edx
    xorl %ecx, %ecx
1:
    leal (%edx, %ecx), %eax
    movzwl %ax, %eax
    addl %esi, %eax
    testb $0x01, %bh
    jz 2f
    andl $~0x00100000, %eax
2:
    movb (%edi, %ecx), %dl
    movb %dl, (%eax)
    movzwl %bp, %edx
    incl %ecx
    cmpl $BR_SIZE, %ecx
    jl 1b

    movb $0, STAGE_DISPATCHING(%edi)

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

    /* Restore caller's full SS:ESP and NMI state. */
    movl %ebx, %eax
    shrl $16, %eax
    movw %ax, %ss
    movl %ebp, %esp
    RESTORE_NMI

    /* Restore A20 to Bregs.a20 (the caller's entry state, or the new state
     * requested by INT 15h AX=2400/2401) before yielding or returning. */
    movw %sp, %si
    cmpb $0, %ss:BR_A20(%si)
    jne 1f
    inb $0x92, %al
    andb $0xFC, %al
    outb %al, $0x92
1:
    cmpb $0, %ss:BR_RESUME(%si)
    jne yield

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
    movw %sp, %si
    movb $0, %ss:BR_RESUME(%si)
    sti
    nop
    nop
    cli
    jmp redispatch

/* =========================================================================
 * Rust -> 16-bit real mode boot handoff (0x0000:0x7C00)
 * Called as: extern "C" fn(boot_drive: u8) -> !
 * ========================================================================= */
.if RUST64
.code64
boot_16_entry:
    cli
    movzbl %dil, %edi                   /* boot drive survives the mode switches */
    MASK_NMI
    /* INT 19h may abandon an active dispatch instead of returning through
     * rm16_exit. Restore that caller's NMI state, not the current gate. */
    movq (FSEG_BASE + hdr_stack_top), %rax
    subq $STAGE_SIZE, %rax
    cmpb $0, STAGE_DISPATCHING(%rax)
    je 1f
    movb STAGE_NMI_SAVED(%rax), %bl
    movb $0, STAGE_DISPATCHING(%rax)
1:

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
.else
.code32
boot_16_entry:
    cli
    movzbl 4(%esp), %edi
    MASK_NMI
    movl (FSEG_BASE + hdr_stack_top), %eax
    subl $STAGE_SIZE, %eax
    cmpb $0, STAGE_DISPATCHING(%eax)
    je 1f
    movb STAGE_NMI_SAVED(%eax), %bl
    movb $0, STAGE_DISPATCHING(%eax)
1:
    lgdt (FSEG_BASE + shim_gdt_ptr32)
.endif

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
    movl $0x7C00, %esp
    RESTORE_NMI
    xorb %al, %al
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
 * The Rust GDT uses the same selectors: 0x08 for protected-mode IDT gates,
 * 0x18 for long-mode gates, and 0x10 for flat data.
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

.if RUST64
shim_gdt_ptr64:
    .word shim_gdt_end - shim_gdt - 1
    .quad FSEG_BASE + shim_gdt
.endif

rmode_idt_ptr:
    .word 0x03FF
    .long 0x00000000
