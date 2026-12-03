/*
 * Real-mode 16-bit MBR test payload loaded at 0x0000:0x7C00 by crabios INT 19h.
 * Exercises:
 *   1. INT 10h AH=0Eh (teletype output via 16->64 trampoline)
 *   2. INT 12h        (fast 16-bit BDA conventional memory size)
 *   3. INT 15h E820h  (E820 memory map via 16->64 trampoline)
 *   4. INT 13h AH=41h (EDD check) & AH=42h (LBA 1 read from NVMe via crabefi-drivers!)
 *   5. Prints LBA 1 string via INT 10h and exits QEMU via isa-debug-exit (0xF4).
 */
.code16
.text
.global _start
_start:
    cli
    xorw %ax, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    movw $0x7C00, %sp
    sti

    /* Save boot drive DL */
    movb %dl, boot_drive

    /* 1. Print banner via INT 10h AH=0Eh */
    movw $msg_banner, %si
    call print_str

    /* 2. Test INT 12h (fast 16-bit BDA conventional memory) */
    int $0x12
    cmpw $632, %ax
    jne fail_int12
    movw $msg_int12_ok, %si
    call print_str

    /* 3. Test INT 15h AX=E820h */
    xorl %ebx, %ebx
    movw $0x8000, %di
    movl $0x534D4150, %edx
    movl $20, %ecx
    movl $0x0000E820, %eax
    int $0x15
    jc fail_e820
    cmpl $0x534D4150, %eax
    jne fail_e820
    movw $msg_e820_ok, %si
    call print_str

    /* 4. Test INT 13h AH=41h (EDD extensions check) */
    movb $0x41, %ah
    movw $0x55AA, %bx
    movb boot_drive, %dl
    int $0x13
    jc fail_edd
    cmpw $0xAA55, %bx
    jne fail_edd

    /* 5. Test INT 13h AH=42h (Extended LBA Read of LBA 1 -> 0x0000:0x8200) */
    movb $0x42, %ah
    movb boot_drive, %dl
    movw $dap, %si
    int $0x13
    jc fail_read

    /* Print the null-terminated string loaded from NVMe LBA 1! */
    movw $0x8200, %si
    call print_str

    movw $msg_all_pass, %si
    call print_str

    /* Exit QEMU cleanly with exit code 0 (isa-debug-exit: (val << 1) | 1 -> 1, or val=0 -> 1) */
    movb $0x00, %al
    outb %al, $0xF4
halt_loop:
    hlt
    jmp halt_loop

fail_int12:
    movw $msg_fail_int12, %si
    call print_str
    jmp fail_exit

fail_e820:
    movw $msg_fail_e820, %si
    call print_str
    jmp fail_exit

fail_edd:
    movw $msg_fail_edd, %si
    call print_str
    jmp fail_exit

fail_read:
    movw $msg_fail_read, %si
    call print_str

fail_exit:
    movb $0x01, %al
    outb %al, $0xF4
    jmp halt_loop

print_str:
    lodsb
    testb %al, %al
    jz 1f
    movb $0x0E, %ah
    xorw %bx, %bx
    int $0x10
    jmp print_str
1:
    ret

boot_drive:
    .byte 0

.align 4
dap:
    .byte 16            /* size */
    .byte 0             /* reserved */
    .word 1             /* sector count */
    .word 0x8200        /* buffer offset */
    .word 0x0000        /* buffer segment */
    .quad 1             /* LBA 1 */

msg_banner:     .asciz "\r\n[MBR 16-bit] Hello from real mode at 0x7C00!\r\n"
msg_int12_ok:   .asciz "[MBR 16-bit] INT 12h OK (632 KiB)\r\n"
msg_e820_ok:    .asciz "[MBR 16-bit] INT 15h E820 OK\r\n"
msg_all_pass:   .asciz "\r\n[MBR 16-bit] ALL REAL-MODE BIOS TESTS PASSED!\r\n"
msg_fail_int12: .asciz "[MBR 16-bit] FAIL: INT 12h\r\n"
msg_fail_e820:  .asciz "[MBR 16-bit] FAIL: INT 15h E820\r\n"
msg_fail_edd:   .asciz "[MBR 16-bit] FAIL: INT 13h AH=41h\r\n"
msg_fail_read:  .asciz "[MBR 16-bit] FAIL: INT 13h AH=42h\r\n"

.org 510
.word 0xAA55
