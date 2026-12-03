//! 32-bit coreboot entry point -> 64-bit long mode transition.
//!
//! Identity-maps physical memory in `PML4` (which lives below 4 GiB and is
//! reused by `crabios-core`'s 16<->64 trampoline):
//! - with 1 GiB pages (CPUID `pdpe1gb`): the CPU's whole physical address
//!   space (`CPUID 0x80000008`), up to 32 TiB;
//! - otherwise: the first 64 GiB with 2 MiB pages.
//!
//! Accesses outside the map raise a page fault, which `crabios-core`'s IDT
//! reports.

use core::arch::global_asm;

global_asm!(
    r#"
.section .entry32, "ax"
.code32

.global _start
_start:
    cli
    cld

    // Save coreboot table pointer (ESI/EDI/EBP survive CPUID).
    mov esi, [esp + 4]

    // Clear PML4 and the PDPT area (64 + 1 pages).
    lea edi, [PML4]
    xor eax, eax
    mov ecx, 65 * 1024
    rep stosd

    // EDI = physical address bits, clamped to [32, 45].
    mov eax, 0x80000000
    cpuid
    mov ebp, eax
    mov edi, 36
    cmp ebp, 0x80000008
    jb 1f
    mov eax, 0x80000008
    cpuid
    movzx edi, al
1:
    cmp edi, 45
    jbe 2f
    mov edi, 45
2:
    cmp edi, 32
    jae 3f
    mov edi, 32
3:
    // 1 GiB pages supported?
    cmp ebp, 0x80000001
    jb .Lmap_2m
    mov eax, 0x80000001
    cpuid
    bt edx, 26
    jnc .Lmap_2m

    // EBX = number of 1 GiB entries = 1 << (bits - 30)
    mov ecx, edi
    sub ecx, 30
    mov ebx, 1
    shl ebx, cl
    lea edi, [PDPTS]
    xor ecx, ecx
.Lfill_1g:
    mov eax, ecx
    shl eax, 30
    or eax, 0x83                // present | writable | page size
    mov edx, ecx
    shr edx, 2
    mov [edi + ecx * 8], eax
    mov [edi + ecx * 8 + 4], edx
    inc ecx
    cmp ecx, ebx
    jb .Lfill_1g

    // One PML4 entry per 512 GiB.
    add ebx, 511
    shr ebx, 9
    lea eax, [PDPTS]
    or eax, 0x03
    lea edi, [PML4]
    xor ecx, ecx
.Lfill_pml4:
    mov [edi + ecx * 8], eax
    add eax, 0x1000
    inc ecx
    cmp ecx, ebx
    jb .Lfill_pml4
    jmp .Lpaging

.Lmap_2m:
    // PML4[0] -> PDPTS[0]; 64 PDPT entries -> PD pages; 2 MiB pages.
    lea edi, [PML4]
    lea eax, [PDPTS]
    or eax, 0x03
    mov [edi], eax

    lea eax, [PD]
    or eax, 0x03
    lea edi, [PDPTS]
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

.Lpaging:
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
PDPTS:
    .skip 64 * 4096
PD:
    .skip 64 * 4096
"#
);
