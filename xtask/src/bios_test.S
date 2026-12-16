/*
 * Stage 2 real-mode BIOS test program, loaded at 0x0000:0x0600 by
 * `mbr_test.S`. Every check prints "[T] <name> OK" (or "[T] FAIL: <name>" and
 * halts) via INT 10h teletype, which crabios mirrors to the serial console;
 * `xtask` checks the markers. Finishes with "[T] ALL TESTS PASSED" and halts.
 *
 * Disk layout expected on every test disk (written by xtask):
 *   LBA 64: NUL-terminated magic line printed by the drive test
 *   LBA 65: scratch sector for the write test
 */
.code16
.text
.global _start
_start:
    cli
    xorw %ax, %ax
    movw %ax, %ds
    movw %ax, %es
    movw $0x9000, %ax
    movw %ax, %ss
    movw $0xF000, %sp
    sti
    cld
    movb %dl, boot_drive

    /* A software INT 19h abandons an active dispatch and boots the MBR
     * again. The cookie lives outside either stage's loaded image. */
    movw $name_reboot, %si
    cmpl $0x51424F54, 0x9000
    je 1f
    movl $0x51424F54, 0x9000
    int $0x19
    jmp fail
1:
    movl $0, 0x9000
    call pass

    movw $msg_start, %si
    call print_str

/* ---- VBE (decides whether the VGA text read-back tests apply) ---------- */
test_vbe:
    movw $name_vbe, %si
    movl $0x32454256, vbe_buf               /* "VBE2" */
    movw $0x4F00, %ax
    movw $vbe_buf, %di
    int $0x10
    cmpw $0x004F, %ax
    jne no_vbe
    cmpl $0x41534556, vbe_buf               /* "VESA" */
    jne fail
    lesw vbe_buf + 14, %bx                  /* mode list far pointer */
    cmpw $0x0118, %es:(%bx)
    jne fail
    cmpw $0xFFFF, %es:2(%bx)
    jne fail
    lesw vbe_buf + 6, %bx                   /* OEM string far pointer */
    cmpb $'c', %es:(%bx)
    jne fail
    xorw %ax, %ax
    movw %ax, %es
    movw $0x4F01, %ax
    movw $0x0118, %cx
    movw $mode_buf, %di
    int $0x10
    cmpw $0x004F, %ax
    jne fail
    cmpl $0, mode_buf + 40                  /* PhysBasePtr */
    je fail
    movb $1, has_fb
    call pass
    jmp test_mode
no_vbe:
    movw $msg_vbe_none, %si
    call print_str

/* ---- Unsupported video modes are refused ------------------------------ */
test_mode:
    movw $name_mode, %si
    movw $0x0013, %ax                       /* 320x200 graphics: refused */
    int $0x10
    movb $0x0F, %ah
    decw %sp                               /* caller stack need not be aligned */
    int $0x10
    incw %sp
    cmpb $0x03, %al
    jne fail
    call pass

/* ---- Full ESP and wrapped IP:CS:FLAGS across a BIOS call -------------- */
test_stack:
    movw $name_stack, %si
    cli
    movw $0x2000, %ax
    movw %ax, %ss
    movl $0x12340006, %esp
    clc
    movw $0xFE00, %ax                      /* unsupported INT 15h sets CF */
    int $0x15                              /* CPU frame at SS:0000, Bregs wraps */
    setc %al
    movl %esp, %edx
    movw $0x9000, %cx
    movw %cx, %ss
    movl $0xF000, %esp
    sti
    cmpl $0x12340006, %edx
    jne fail
    cmpb $1, %al
    jne fail
    call pass

/* ---- VGA text buffer, AH=08h, AH=13h with attributes, AH=06h window ---- */
test_vga:
    cmpb $0, has_fb
    jne test_int12                          /* no legacy VGA read-back on LFB */
    movw $name_vga, %si
    movb $0x02, %ah
    xorw %bx, %bx
    xorw %dx, %dx
    int $0x10
    movb $0x0E, %ah
    movb $'V', %al
    int $0x10
    movw $0xB800, %ax
    movw %ax, %fs
    cmpw $0x0756, %fs:0
    jne fail
    movb $0x02, %ah
    xorw %bx, %bx
    xorw %dx, %dx
    int $0x10
    movb $0x08, %ah
    int $0x10
    cmpw $0x0756, %ax
    jne fail

    /* AH=13h AL=02h: (char, attr) pairs at row 1, cursor not moved */
    movw $0x1302, %ax
    xorw %bx, %bx
    movw $2, %cx
    movw $0x0100, %dx
    movw $str_pairs, %bp
    int $0x10
    cmpw $0x1F41, %fs:160
    jne fail
    cmpw $0x2E42, %fs:162
    jne fail
    movb $0x03, %ah
    xorw %bx, %bx
    int $0x10
    cmpw $0x0000, %dx                       /* cursor still at (0,0) */
    jne fail

    /* AH=06h: clear window (1,0)-(1,1) with attribute 0x30, (1,2) untouched */
    movw $0xB800, %ax
    movw %ax, %fs
    movw $0x0743, %fs:164
    movw $0x0600, %ax
    movb $0x30, %bh
    movw $0x0100, %cx
    movw $0x0101, %dx
    int $0x10
    cmpw $0x3020, %fs:160
    jne fail
    cmpw $0x3020, %fs:162
    jne fail
    cmpw $0x0743, %fs:164
    jne fail
    call pass

/* ---- INT 12h --------------------------------------------------------- */
test_int12:
    movw $name_int12, %si
    int $0x12
    cmpw $639, %ax
    jne fail
    call pass

/* ---- E820: sorted, non-overlapping ----------------------------------- */
test_e820:
    movw $name_e820, %si
    xorl %ebx, %ebx
    movl $0, prev_end
    movl $0, prev_end + 4
    movw $0, e820_count
1:
    movw $e820_buf, %di
    movl $0x534D4150, %edx
    movl $24, %ecx
    movl $0xE820, %eax
    int $0x15
    jc fail
    cmpl $0x534D4150, %eax
    jne fail
    movl e820_buf + 4, %eax                 /* base >= previous end */
    cmpl prev_end + 4, %eax
    ja 2f
    jb fail
    movl e820_buf, %eax
    cmpl prev_end, %eax
    jb fail
2:
    cmpl $1, e820_buf + 16                /* usable RAM starting at/above 4 GiB */
    jne 3f
    cmpl $0, e820_buf + 4
    je 3f
    movb $1, has_high_ram
3:
    movl e820_buf, %eax
    addl e820_buf + 8, %eax
    movl %eax, prev_end
    movl e820_buf + 4, %eax
    adcl e820_buf + 12, %eax
    movl %eax, prev_end + 4
    incw e820_count
    testl %ebx, %ebx
    jnz 1b
    cmpw $3, e820_count
    jb fail
    call pass
    cmpb $0, has_high_ram
    je test_e801
    movw $name_high_ram, %si
    call pass

/* ---- E801: memory above 16 MiB reported ------------------------------- */
test_e801:
    movw $name_e801, %si
    movw $0xE801, %ax
    int $0x15
    jc fail
    testw %bx, %bx
    jz fail
    call pass

/* ---- Timer: BDA ticks advance with interrupts enabled ----------------- */
test_timer:
    movw $name_timer, %si
    sti
    xorb %ah, %ah
    int $0x1A
    movw %dx, tick0
    movl $5000000, %edi
1:
    xorb %ah, %ah
    int $0x1A
    cmpw tick0, %dx
    jne 2f
    decl %edi
    jnz 1b
    jmp fail
2:
    call pass

/* ---- Keyboard buffer: AH=05h store, AH=01h peek, AH=00h read ---------- */
test_kbd:
    movw $name_kbd, %si
    movb $0x05, %ah
    movw $0x1E61, %cx
    int $0x16
    testb %al, %al
    jnz fail
    movb $0x01, %ah
    int $0x16
    jz fail
    cmpw $0x1E61, %ax
    jne fail
    movb $0x00, %ah
    int $0x16
    cmpw $0x1E61, %ax
    jne fail
    movb $0x01, %ah
    int $0x16
    jnz fail
    call pass

/* ---- PS/2 key through IRQ1: xtask presses 'a' once "KBD IRQ WAIT" is
 *      printed; a chained INT 09h hook must run and the key reach INT 16h -- */
test_kbd_irq:
    movw $name_kbd_irq, %si
    cli
    movw 0x24, %ax
    movw %ax, old_09
    movw 0x26, %ax
    movw %ax, old_09+2
    movw $int09_hook, 0x24
    movw $0, 0x26
    sti
    movw $msg_kbd_wait, %si
    call print_str
    movw $name_kbd_irq, %si
    xorb %ah, %ah
    int $0x1A
    movw %dx, tick0
1:
    cmpw $0, irq1_count
    jne 2f
    xorb %ah, %ah
    int $0x1A
    subw tick0, %dx
    cmpw $182, %dx              /* about 10 seconds */
    jb 1b
    jmp fail
2:
    cli
    movw old_09, %ax
    movw %ax, 0x24
    movw old_09+2, %ax
    movw %ax, 0x26
    sti
    movb $0x01, %ah
    int $0x16
    jz fail
    movb $0x00, %ah
    int $0x16
    cmpw $0x1E61, %ax
    jne fail
    call pass

/* ---- Blocking INT 16h yields: an INT 1Ch hook stores the key from inside
 *      the timer interrupt (a nested BIOS call during the blocking call) -- */
test_nested:
    movw $name_nested, %si
    cli
    movw 0x70, %ax
    movw %ax, old_1c
    movw 0x72, %ax
    movw %ax, old_1c + 2
    movw $int1c_hook, 0x70
    movw $0, 0x72
    movw $0, hook_ticks
    sti
    movb $0x00, %ah
    int $0x16
    cli
    movw old_1c, %bx
    movw %bx, 0x70
    movw old_1c + 2, %bx
    movw %bx, 0x72
    sti
    cmpw $0x2C7A, %ax
    jne fail
    cmpw $3, hook_ticks
    jb fail
    call pass

/* ---- ACPI RSDP in 0xE0000..0xFFFFF, SMBIOS anchor in the F-segment ---- */
test_rsdp:
    movw $name_rsdp, %si
    movw $0xE000, %bx
1:
    movw %bx, %es
    cmpl $0x20445352, %es:0                 /* "RSD " */
    jne 2f
    cmpl $0x20525450, %es:4                 /* "PTR " */
    je 3f
2:
    incw %bx
    jnz 1b
    jmp fail_es
3:
    xorw %ax, %ax
    movw %ax, %es
    call pass

test_smbios:
    movw $name_smbios, %si
    movw $0xF000, %bx
1:
    movw %bx, %es
    cmpl $0x5F4D535F, %es:0                 /* "_SM_" */
    je 2f
    incw %bx
    jnz 1b
    jmp fail_es
2:
    xorw %ax, %ax
    movw %ax, %es
    call pass

/* ---- EDD: AH=41h + AH=48h -------------------------------------------- */
test_edd:
    movw $name_edd, %si
    /* Invalid EDD signature: AH=01 must report the previous error. */
    movb boot_drive, %dl
    xorw %bx, %bx
    movb $0x41, %ah
    int $0x13
    jnc fail
    movb $0x01, %ah
    int $0x13
    jnc fail
    cmpb $0x01, %ah
    jne fail
    movb $0x41, %ah
    movw $0x55AA, %bx
    movb boot_drive, %dl
    int $0x13
    jc fail
    cmpw $0xAA55, %bx
    jne fail
    testb $1, %cl
    jz fail
    movw $0x1A, edd_buf
    movb $0x48, %ah
    movb boot_drive, %dl
    pushw %si
    movw $edd_buf, %si
    int $0x13
    popw %si
    jc fail
    cmpw $512, edd_buf + 24
    jne fail
    call pass

/* ---- Every drive: print its LBA 64 magic line ------------------------- */
test_drives:
    movb 0x475, %al
    movb %al, num_drives
    testb %al, %al
    jz fail_drives
    movb $0x80, cur_drive
1:
    movw $1, dap_magic + 2
    movb $0x42, %ah
    movb cur_drive, %dl
    movw $dap_magic, %si
    int $0x13
    jc fail_drives
    movw $0x8200, %si
    call print_str
    incb cur_drive
    movb cur_drive, %al
    subb $0x80, %al
    cmpb num_drives, %al
    jb 1b

/* ---- Stress: 400 reads per drive (USB transfers allocate DMA buffers) --- */
test_stress:
    movw $name_stress, %si
    movb $0x80, cur_drive
1:
    movw $400, stress_left
2:
    movw $1, dap_magic + 2
    movb $0x42, %ah
    movb cur_drive, %dl
    pushw %si
    movw $dap_magic, %si
    int $0x13
    popw %si
    jc fail
    decw stress_left
    jnz 2b
    incb cur_drive
    movb cur_drive, %al
    subb $0x80, %al
    cmpb num_drives, %al
    jb 1b
    call pass

/* ---- Out-of-range read fails and reports 0 sectors transferred -------- */
test_bounds:
    movw $name_bounds, %si
    movw $1, dap_bad + 2
    movb $0x42, %ah
    movb boot_drive, %dl
    pushw %si
    movw $dap_bad, %si
    int $0x13
    popw %si
    jnc fail
    cmpw $0, dap_bad + 2
    jne fail
    call pass

/* On the non-long-mode test CPU, a flat EDD buffer above 4 GiB must be
 * rejected rather than being truncated to the low address (0x8600). */
    movl $0x80000000, %eax
    cpuid
    cmpl $0x80000001, %eax
    jb 1f
    movl $0x80000001, %eax
    cpuid
    testl $(1 << 29), %edx
    jnz test_write
1:
    movw $0xA55A, 0x8600
    .macro reject_flat32 command, dap
        movw $\dap, %si
        movw $1, \dap + 2
        movb boot_drive, %dl
        movw $\command, %ax
        int $0x13
        movw $name_flat32, %si
        jnc fail
        cmpb $1, %ah
        jne fail
        cmpw $0, \dap + 2
        jne fail
    .endm
    reject_flat32 0x4200, dap_high
    reject_flat32 0x4300, dap_high
    reject_flat32 0x4200, dap_cross
    cmpw $0xA55A, 0x8600
    jne fail
    call pass

/* ---- Write + read-back on every writable drive (at least one) ---------- */
test_write:
    movw $name_write, %si
    movb $0, wrote_any
    movb $0x80, cur_drive
1:
    movw $0x8400, %di                       /* pattern: byte i = i ^ drive */
    xorw %cx, %cx
2:
    movb %cl, %al
    xorb cur_drive, %al
    stosb
    incw %cx
    cmpw $512, %cx
    jb 2b
    movw $1, dap_write + 2
    movb $0x43, %ah
    xorb %al, %al
    movb cur_drive, %dl
    pushw %si
    movw $dap_write, %si
    int $0x13
    popw %si
    jc 3f                                   /* read-only drive */
    movw $1, dap_readback + 2
    movb $0x42, %ah
    movb cur_drive, %dl
    pushw %si
    movw $dap_readback, %si
    int $0x13
    popw %si
    jc fail
    pushw %si
    movw $0x8400, %si
    movw $0x8600, %di
    movw $512, %cx
    repe cmpsb
    popw %si
    jne fail
    movb $1, wrote_any
3:
    incb cur_drive
    movb cur_drive, %al
    subb $0x80, %al
    cmpb num_drives, %al
    jb 1b
    cmpb $0, wrote_any
    je fail
    call pass

/* ---- A20: disable/enable is honoured and preserved across BIOS calls --- */
test_a20:
    movw $name_a20, %si
    movw $0x2402, %ax
    int $0x15
    jc fail
    cmpb $1, %al
    jne fail
    movw $0x2400, %ax
    int $0x15
    jc fail
    movw $0xFFFF, %ax
    movw %ax, %fs
    movb $0x5A, 0x8000
    cmpb $0x5A, %fs:0x8010                  /* 0x108000 wraps to 0x8000 */
    jne fail
    movw $0x2402, %ax                       /* still off after a BIOS call */
    int $0x15
    cmpb $0, %al
    jne fail
    movb $0xA5, 0x8000
    cmpb $0xA5, %fs:0x8010
    jne fail
    movw $0x2401, %ax
    int $0x15
    jc fail
    movb $0x11, %fs:0x8010
    movb $0x22, 0x8000
    cmpb $0x11, %fs:0x8010
    jne fail
    /* Even when 0x100000 holds ~[0x00000], a BIOS call must see A20 enabled. */
    movb 0x0000, %al
    notb %al
    movb %al, %fs:0x0010
    movw $0x2402, %ax
    int $0x15
    jc fail
    cmpb $1, %al
    jne fail
    call pass

/* ---- PCI BIOS -------------------------------------------------------- */
test_pci:
    movw $name_pci, %si
    movw $0xB101, %ax
    int $0x1A
    jc fail
    testb %ah, %ah
    jnz fail
    cmpl $0x20494350, %edx                  /* "PCI " */
    jne fail
    movw $0xB102, %ax                       /* Q35 host bridge at 00:00.0 */
    movw $0x29C0, %cx
    movw $0x8086, %dx
    pushw %si
    xorw %si, %si
    int $0x1A
    popw %si
    jc fail
    testw %bx, %bx
    jnz fail
    movw $0xB109, %ax                       /* config word 0 = vendor */
    xorw %di, %di
    int $0x1A
    jc fail
    cmpw $0x8086, %cx
    jne fail
    call pass

/* ---- RTC ------------------------------------------------------------- */
test_rtc:
    movw $name_rtc, %si
    movb $0x02, %ah
    int $0x1A
    jc fail
    cmpb $0x23, %ch
    ja fail
    movb $0x04, %ah
    int $0x1A
    jc fail
    cmpb $0x20, %ch
    jne fail
    call pass

    movw $msg_all_pass, %si
    call print_str
halt:
    cli
    hlt
    jmp halt

/* ===================================================================== */

int09_hook:
    incw %cs:irq1_count
    ljmp *%cs:old_09

int1c_hook:
    pushw %ax
    pushw %cx
    pushw %ds
    xorw %ax, %ax
    movw %ax, %ds
    incw hook_ticks
    cmpw $3, hook_ticks
    jne 1f
    movb $0x05, %ah
    movw $0x2C7A, %cx
    int $0x16
1:
    popw %ds
    popw %cx
    popw %ax
    iret

fail_es:
    xorw %ax, %ax
    movw %ax, %es
    jmp fail
fail_drives:
    movw $name_drives, %si
fail:
    pushw %si
    movw $msg_fail, %si
    call print_str
    popw %si
    call print_str
    movw $msg_crlf, %si
    call print_str
    jmp halt

/* Print "[T] <name at SI> OK\r\n" */
pass:
    pushw %si
    movw $msg_tag, %si
    call print_str
    popw %si
    call print_str
    movw $msg_ok, %si
    call print_str
    ret

print_str:
    pushw %si
1:
    lodsb
    testb %al, %al
    jz 2f
    movb $0x0E, %ah
    xorw %bx, %bx
    int $0x10
    jmp 1b
2:
    popw %si
    ret

/* ===================================================================== */

boot_drive: .byte 0
has_fb:     .byte 0
num_drives: .byte 0
cur_drive:  .byte 0
wrote_any:  .byte 0
.align 2
tick0:       .word 0
hook_ticks:  .word 0
irq1_count:  .word 0
old_09:      .word 0, 0
old_1c:      .word 0, 0
stress_left: .word 0
has_high_ram: .byte 0
e820_count:  .word 0
.align 4
prev_end:   .long 0, 0
e820_buf:   .space 24
edd_buf:    .space 32

.align 4
dap_magic:    .byte 16, 0; .word 1, 0x8200, 0x0000; .quad 64
dap_write:    .byte 16, 0; .word 1, 0x8400, 0x0000; .quad 65
dap_readback: .byte 16, 0; .word 1, 0x8600, 0x0000; .quad 65
dap_bad:      .byte 16, 0; .word 1, 0x8600, 0x0000; .quad 0xFFFFFFFFFFFFFF00
dap_high:     .byte 24, 0; .word 1, 0xFFFF, 0xFFFF; .quad 65; .quad 0x100008600
dap_cross:    .byte 24, 0; .word 1, 0xFFFF, 0xFFFF; .quad 65; .quad 0xFFFFFF00

str_pairs: .byte 'A', 0x1F, 'B', 0x2E

name_vbe:    .asciz "VBE"
name_mode:   .asciz "MODE"
name_stack:  .asciz "STACK"
name_reboot: .asciz "REBOOT"
name_vga:    .asciz "VGA"
name_int12:  .asciz "INT12"
name_e820:   .asciz "E820"
name_e801:   .asciz "E801"
name_timer:  .asciz "TIMER"
name_kbd:    .asciz "KBD"
name_nested: .asciz "NESTED"
name_kbd_irq: .asciz "KBD IRQ"
name_rsdp:   .asciz "RSDP"
name_smbios: .asciz "SMBIOS"
name_edd:    .asciz "EDD"
name_drives: .asciz "DRIVES"
name_stress: .asciz "STRESS"
name_bounds: .asciz "BOUNDS"
name_flat32: .asciz "FLAT32"
name_high_ram: .asciz "E820 HIGH"
name_write:  .asciz "WRITE"
name_a20:    .asciz "A20"
name_pci:    .asciz "PCIBIOS"
name_rtc:    .asciz "RTC"

msg_start:    .asciz "\r\n[T] stage 2 running\r\n"
msg_vbe_none: .asciz "[T] VBE NONE\r\n"
msg_tag:      .asciz "[T] "
msg_ok:       .asciz " OK\r\n"
msg_fail:     .asciz "[T] FAIL: "
msg_crlf:     .asciz "\r\n"
msg_kbd_wait: .asciz "[T] KBD IRQ WAIT\r\n"
msg_all_pass: .asciz "[T] ALL TESTS PASSED\r\n"

.align 16
vbe_buf:  .space 512
mode_buf: .space 256
