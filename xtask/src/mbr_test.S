/*
 * Real-mode 16-bit MBR test payload loaded at 0x0000:0x7C00 by crabios INT 19h.
 * Exercises:
 *   1. INT 10h AH=02h/0Eh + legacy VGA text buffer 0xB800:0000 read-back
 *   2. INT 12h        (fast 16-bit BDA conventional memory size)
 *   3. INT 15h E820h  (E820 memory map via 16->64 trampoline)
 *   4. INT 13h AH=41h (EDD check), AH=42h (NVMe LBA 1 read), AH=43h (NVMe LBA 2 write + read-back)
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

    movb %dl, boot_drive

    /* 1. Reset cursor to (0,0) and write 'V' via INT 10h AH=0Eh, then verify 0xB800:0000 */
    movb $0x02, %ah
    xorw %bx, %bx
    xorw %dx, %dx
    int $0x10

    movb $0x0E, %ah
    movb $'V', %al
    int $0x10

    movw $0xB800, %ax
    movw %ax, %fs
    movw %fs:0x0000, %ax
    cmpw $0x0756, %ax       /* 'V' (0x56) with attr 0x07 */
    jne fail_vga

    movw $msg_vga_ok, %si
    call print_str

    /* 2. Test INT 12h (fast 16-bit BDA) */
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

    /* 4. Test INT 13h AH=41h + AH=42h (NVMe LBA 1 read -> 0x8200) */
    movb $0x41, %ah
    movw $0x55AA, %bx
    movb boot_drive, %dl
    int $0x13
    jc fail_disk
    cmpw $0xAA55, %bx
    jne fail_disk

    movb $0x42, %ah
    movb boot_drive, %dl
    movw $dap_read1, %si
    int $0x13
    jc fail_disk
    movw $0x8200, %si
    call print_str

    /* 5. Verify INT 13h AH=43h on read-only NVMe returns CF=1 (write-protected) */
    movb $0x43, %ah
    movb $0x00, %al
    movb boot_drive, %dl
    movw $dap_write2, %si
    int $0x13
    jnc fail_disk

    /* 6. Read LBA 1 from second drive (0x81 = AHCI SATA!) -> 0x8600 */
    movb $0x42, %ah
    movb $0x81, %dl
    movw $dap_read1_sata, %si
    int $0x13
    jc fail_disk
    movw $0x8600, %si
    call print_str

    movw $msg_all_pass, %si
    call print_str

    movb $0x00, %al
    outb %al, $0xF4
halt_loop:
    hlt
    jmp halt_loop

fail_vga:
    movw $msg_fail, %si
    call print_str
    jmp fail_exit
fail_int12:
fail_e820:
fail_disk:
    movw $msg_fail, %si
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

boot_drive: .byte 0

.align 4
dap_read1:      .byte 16, 0; .word 1, 0x8200, 0x0000; .quad 1
dap_write2:     .byte 16, 0; .word 1, 0x8400, 0x0000; .quad 2
dap_read1_sata: .byte 16, 0; .word 1, 0x8600, 0x0000; .quad 1

msg_vga_ok:     .asciz "\r\n[MBR] VGA 0xB8000 OK\r\n"
msg_int12_ok:   .asciz "[MBR] INT 12h OK\r\n"
msg_e820_ok:    .asciz "[MBR] E820 OK\r\n"
msg_all_pass:   .asciz "[MBR] ALL TESTS PASSED!\r\n"
msg_fail:       .asciz "[MBR] FAIL!\r\n"

.org 510
.word 0xAA55
