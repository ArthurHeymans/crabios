/* Standalone x86_64 coreboot payload for crabios.
 *
 * Linked at 32 MiB (0x0200_0000) so low memory (< 16 MiB) stays completely
 * free for legacy real-mode bootloaders and Linux kernels loaded at 1 MiB.
 */
OUTPUT_FORMAT("elf64-x86-64")
OUTPUT_ARCH(i386:x86-64)
ENTRY(_start)

PHDRS {
    code PT_LOAD FLAGS(5);
    rodata PT_LOAD FLAGS(4);
    data PT_LOAD FLAGS(6);
}

SECTIONS {
    . = 0x02000000;
    __firmware_start = .;

    .entry32 : ALIGN(4096) { KEEP(*(.entry32)) } :code
    .text : ALIGN(4096) {
        *(.text .text.*)
    } :code

    .rodata : ALIGN(4096) {
        *(.rodata .rodata.*)
    } :rodata

    .data : ALIGN(4096) {
        *(.data .data.*)
    } :data

    .page_tables : ALIGN(4096) {
        *(.page_tables)
    } :data

    .bss : ALIGN(4096) {
        _bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        _bss_end = .;
    } :data

    .stack : ALIGN(4096) {
        _stack_bottom = .;
        . += 0x40000; /* 256 KiB stack */
        _stack_top = .;
    } :data

    __firmware_end = ALIGN(4096);

    /DISCARD/ : { *(.comment) *(.note*) *(.eh_frame*) *(.debug*) }
}
