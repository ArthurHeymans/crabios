//! 32-bit coreboot entry point -> 64-bit Long Mode transition.
//!
//! Identity-maps the first 64 GiB using 2 MiB pages in `PML4` (which lives
//! below 4 GiB and is reused by `crabios-core`'s 16<->64 trampoline).

use core::arch::global_asm;

global_asm!(
    r#"
.section .entry32, "ax"
.code32

.global _start
_start:
    cli

    // Save coreboot table pointer from stack before CPUID clobbers regs
    mov esi, [esp + 4]

    // Build 64 GiB identity-mapped 4-level page tables (2 MiB pages)
    lea edi, [PML4]
    lea eax, [PDPT]
    or eax, 0x03
    mov [edi], eax
    mov dword ptr [edi + 4], 0

    lea eax, [PD]
    or eax, 0x03
    lea edi, [PDPT]
    mov ecx, 64
.Lfill_pdpt:
    mov [edi], eax
    mov dword ptr [edi + 4], 0
    add eax, 0x1000
    add edi, 8
    dec ecx
    jnz .Lfill_pdpt

    lea edi, [PD]
    mov eax, 0x83
    xor edx, edx
    mov ecx, 32768
.Lfill_pd:
    mov [edi], eax
    mov [edi + 4], edx
    add eax, 0x200000
    adc edx, 0
    add edi, 8
    dec ecx
    jnz .Lfill_pd

    // Enable PAE
    mov eax, cr4
    or eax, 0x20
    mov cr4, eax

    // Load PML4 into CR3
    lea eax, [PML4]
    mov cr3, eax

    // Enable Long Mode (EFER.LME)
    mov ecx, 0xC0000080
    rdmsr
    or eax, 0x100
    wrmsr

    // Enable Paging (CR0.PG)
    mov eax, cr0
    or eax, 0x80000000
    mov cr0, eax

    lgdt [gdt64_ptr]
    ljmp [long_mode_target]

.align 8
long_mode_target:
    .long long_mode_start
    .word 0x08

.align 16
gdt64_ptr:
    .word gdt64_end - gdt64 - 1
    .quad gdt64

gdt64:
    .quad 0
    .quad 0x00af9a000000ffff
    .quad 0x00cf92000000ffff
gdt64_end:

.code64
.section .text
long_mode_start:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax

    // Clear BSS
    lea rdi, [_bss_start]
    lea rcx, [_bss_end]
    sub rcx, rdi
    xor eax, eax
    rep stosb

    // Set up 64-bit stack
    lea rsp, [_stack_top]
    and rsp, -16

    // Pass coreboot table pointer (zero-extended ESI) in RDI
    mov edi, esi
    call rust_main

.Lhalt:
    hlt
    jmp .Lhalt

.section .page_tables, "aw", @nobits
.align 4096
.global PML4
PML4:
    .skip 4096
PDPT:
    .skip 4096
PD:
    .skip 64 * 4096
"#
);
