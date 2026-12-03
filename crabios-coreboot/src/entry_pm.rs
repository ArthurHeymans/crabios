//! Coreboot entry point for the 32-bit protected-mode payload.

use core::arch::global_asm;

global_asm!(
    r#"
.section .entry32, "ax"
.code32
.global _start
_start:
    cli
    cld
    mov esi, [esp + 4]     // coreboot table pointer

    // Coreboot enters with flat segments, paging off and A20 enabled.
    lea edi, [_bss_start]
    lea ecx, [_bss_end]
    sub ecx, edi
    xor eax, eax
    rep stosb

    lea esp, [_stack_top]
    and esp, -16
    sub esp, 12
    push esi
    call rust_main
.Lhalt:
    hlt
    jmp .Lhalt
"#
);
