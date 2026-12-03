/*
 * crabios 16-bit real-mode BIOS shim (installed at 0xF000:0x0000 = 0xF0000).
 *
 * - Hot BDA-only interrupts (INT 08h, 11h, 12h) execute directly in 16-bit
 *   real mode with zero mode-switch overhead.
 * - All other BIOS interrupts (INT 10h, 13h, 15h, 16h, 19h, 1Ah) save CPU
 *   registers into Bregs at 0x9E00:0x0000 (phys 0x9E000), trampoline to
 *   64-bit long mode, invoke Rust's `crabios_dispatch(vector, &mut Bregs)`,
 *   and return to 16-bit real mode.
 * - `boot_16_entry` transitions from 64-bit Rust to 16-bit real mode and
 *   jumps to 0x0000:0x7C00 with DL = boot_drive.
 */

.equ FSEG_BASE,   0xF0000
.equ BREGS_SEG,   0x9E00
.equ BREGS_PHYS,  0x9E000

.section .shim16.header, "ax"
.code16

/* Header at 0xF000:0x0000 (patched by crabios-core at init time) */
shim_header:
hdr_cr3:          .quad 0               /* +0x00: 64-bit PML4 physical addr (<4G) */
hdr_dispatch_fn:  .quad 0               /* +0x08: extern "C" fn(u32, &mut Bregs) */
hdr_stack_top:    .quad 0               /* +0x10: 64-bit stack top */
hdr_int08:        .word entry_int08     /* +0x18 */
hdr_int10:        .word entry_int10     /* +0x1A */
hdr_int11:        .word entry_int11     /* +0x1C */
hdr_int12:        .word entry_int12     /* +0x1E */
hdr_int13:        .word entry_int13     /* +0x20 */
hdr_int15:        .word entry_int15     /* +0x22 */
hdr_int16:        .word entry_int16     /* +0x24 */
hdr_int19:        .word entry_int19     /* +0x26 */
hdr_int1a:        .word entry_int1a     /* +0x28 */
hdr_iret:         .word entry_iret      /* +0x2A */
hdr_boot16:       .word boot_16_entry   /* +0x2C */
hdr_reserved:     .word 0               /* +0x2E */

.text
.code16

/* =========================================================================
 * Fast 16-bit-only handlers (no mode switch)
 * ========================================================================= */

/* Dummy handler for unhandled IRQs/INTs */
entry_iret:
    iret

/* INT 08h: PIT IRQ0 — increment BDA tick counter at 0x0040:0x006C + PIC EOI */
entry_int08:
    pushw %ax
    pushw %ds
    movw $0x0040, %ax
    movw %ax, %ds
    addl $1, 0x006C
    movb $0x20, %al
    outb %al, $0x20
    popw %ds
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
 * Trampolined interrupt entry stubs
 * ========================================================================= */

.macro INT_STUB name, vec
\name:
    cli
    pushw %ax
    movw $\vec, %ax
    jmp common_int
.endm

INT_STUB entry_int10, 0x10
INT_STUB entry_int13, 0x13
INT_STUB entry_int15, 0x15
INT_STUB entry_int16, 0x16
INT_STUB entry_int19, 0x19
INT_STUB entry_int1a, 0x1A

/* =========================================================================
 * Common 16-bit -> 64-bit -> 16-bit interrupt trampoline
 * ========================================================================= */
common_int:
    pushw %ds
    pushw $BREGS_SEG
    popw %ds

    /* Save vector number */
    movw %ax, 0x2A

    /* Pop saved DS and original AX into Bregs */
    popw %ax
    movw %ax, 0x1C              /* bregs.ds */
    popw %ax
    movl %eax, 0x00             /* bregs.eax (upper 16 bits preserved) */

    movl %ebx, 0x04
    movl %ecx, 0x08
    movl %edx, 0x0C
    movl %esi, 0x10
    movl %edi, 0x14
    movl %ebp, 0x18
    movw %es, 0x1E
    movw %fs, 0x20
    movw %gs, 0x22
    movw %sp, 0x26              /* caller_sp (points to IP, CS, FLAGS) */
    movw %ss, 0x28              /* caller_ss */

    /* Copy caller FLAGS from ss:[sp+4] */
    movw %sp, %bp
    movw 4(%bp), %ax
    movw %ax, 0x24              /* bregs.flags */

    cld

    /* Ensure A20 is enabled via Fast A20 (port 0x92) */
    inb $0x92, %al
    orb $0x02, %al
    andb $0xFE, %al
    outb %al, $0x92

    /* Load GDT (32-bit base) and enter 32-bit Protected Mode */
    lgdtl %cs:shim_gdt_ptr32
    movl %cr0, %eax
    orl $0x00000001, %eax       /* CR0.PE */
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

    /* Enable Long Mode (EFER.LME) */
    movl $0xC0000080, %ecx
    rdmsr
    orl $0x00000100, %eax
    wrmsr

    /* Enable Paging (CR0.PG) */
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

    /* Switch to 64-bit Rust BIOS stack */
    movq (FSEG_BASE + hdr_stack_top), %rsp
    andq $-16, %rsp

    /* Call extern "C" fn(vector: u32, bregs: &mut Bregs) */
    movzwl (BREGS_PHYS + 0x2A), %edi
    movl $BREGS_PHYS, %esi
    movq (FSEG_BASE + hdr_dispatch_fn), %rax
    callq *%rax

    /* Return from 64-bit -> 32-bit compatibility mode */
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

    /* Disable Long Mode (EFER.LME = 0) */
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

    movw $BREGS_SEG, %ax
    movw %ax, %ds

    /* Restore caller SS:SP and update stacked FLAGS */
    movw 0x28, %ss
    movw 0x26, %sp
    movw %sp, %bp
    movw 0x24, %ax
    movw %ax, 4(%bp)

    /* Restore general registers and segments */
    movw 0x1E, %es
    movw 0x20, %fs
    movw 0x22, %gs
    movl 0x18, %ebp
    movl 0x14, %edi
    movl 0x10, %esi
    movl 0x0C, %edx
    movl 0x08, %ecx
    movl 0x04, %ebx
    movl 0x00, %eax
    movw 0x1C, %ds
    iret

/* =========================================================================
 * 64-bit Rust -> 16-bit Real Mode boot handoff (0x0000:0x7C00)
 * Called as: extern "C" fn(boot_drive: u8) -> !
 * ========================================================================= */
.code64
boot_16_entry:
    cli
    /* Save boot_drive (dil) in Bregs.edx */
    movzbl %dil, %eax
    movl %eax, (BREGS_PHYS + 0x0C)

    /* Load shim GDT (64-bit descriptor) */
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

    /* Read boot_drive into DL */
    movw $BREGS_SEG, %ax
    movw %ax, %ds
    movb 0x0C, %dl

    /* Standard MBR boot environment: segments = 0, SP = 0x7C00 */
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
    movb $0x00, %dh

    sti
    ljmpw $0x0000, $0x7C00

/* =========================================================================
 * GDT and Real-Mode IDT descriptors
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
