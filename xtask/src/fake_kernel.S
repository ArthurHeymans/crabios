/*
 * Protected-mode part of the fake bzImage used by the native-boot QEMU test.
 * crabios (via crabefi-boot) jumps to the 64-bit entry at offset 0x200 with
 * RSI = boot_params. Report what was received on COM1, then halt.
 */
.code64
.text
.global _start
_start:
    cli
    hlt

.org 0x200
startup_64:
    cli
    movq %rsi, %r12
    leaq msg_ok(%rip), %rbx
    call puts
    cmpq $0, 0x70(%r12)                 /* boot_params.acpi_rsdp_addr */
    je 1f
    leaq msg_rsdp(%rip), %rbx
    call puts
1:
    /* Check every 20-byte descriptor, including Q35's high ECAM reservation. */
    movzbl 0x1E8(%r12), %ecx
    testl %ecx, %ecx
    jz 2f
    cmpl $128, %ecx
    ja 2f
    leaq 0x2d0(%r12), %rdi
    xorl %eax, %eax                     /* previous end */
    xorl %edx, %edx                     /* RAM and ECAM seen */
6:
    cmpq %rax, (%rdi)
    jb 2f
    movq (%rdi), %rax
    cmpq $0, 8(%rdi)
    je 2f
    addq 8(%rdi), %rax
    jc 2f
    cmpl $1, 16(%rdi)
    jne 7f
    orb $1, %dl
7:
    cmpl $2, 16(%rdi)
    jne 8f
    movl $0xb0000000, %esi
    cmpq %rsi, (%rdi)
    ja 8f
    movl $0xc0000000, %esi
    cmpq %rsi, %rax
    jb 8f
    orb $2, %dl
8:
    addq $20, %rdi
    loop 6b
    cmpb $3, %dl
    jne 2f
    leaq msg_e820(%rip), %rbx
    call puts
2:
    leaq msg_done(%rip), %rbx
    call puts
3:
    cli
    hlt
    jmp 3b

puts:
    movw $0x3F8, %dx
4:
    movb (%rbx), %al
    testb %al, %al
    jz 5f
    outb %al, %dx
    incq %rbx
    jmp 4b
5:
    ret

msg_ok:   .asciz "\r\n[K] CRABIOS_NATIVE_BOOT_OK\r\n"
msg_rsdp: .asciz "[K] RSDP OK\r\n"
msg_e820: .asciz "[K] E820 OK\r\n"
msg_done: .asciz "[K] DONE\r\n"
