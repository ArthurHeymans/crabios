/*
 * Stage 1 test MBR, loaded at 0x0000:0x7C00 by crabios INT 19h.
 * Loads the stage 2 test program (`bios_test.S`, LBA 1..59) to 0x0000:0x0600
 * with INT 13h AH=42h and jumps to it with DL = boot drive.
 */
.code16
.text
.global _start
_start:
    cli
    xorw %ax, %ax
    movw %ax, %ds
    movw %ax, %es
    cmpl $0x7C00, %esp
    jne 1f
    movw $0x9000, %ax                   /* stage 2 is loaded up to 0x7C00 */
    movw %ax, %ss
    movl $0xF000, %esp
    sti

    pushw %dx
    movb $0x42, %ah
    movw $dap, %si
    int $0x13
    popw %dx
    jc 1f
    ljmpw $0x0000, $0x0600

1:
    movw $msg_fail, %si
2:
    lodsb
    testb %al, %al
    jz 3f
    movb $0x0E, %ah
    xorw %bx, %bx
    int $0x10
    jmp 2b
3:
    cli
    hlt
    jmp 3b

.align 4
dap: .byte 16, 0; .word 59, 0x0600, 0x0000; .quad 1

msg_fail: .asciz "[T] FAIL: MBR stack or stage 2 load\r\n"

.org 510
.word 0xAA55
