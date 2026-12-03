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

    /* Everything the image needs at runtime must stay below
     * __firmware_end, which crabios reserves in E820. The linker runs with
     * --orphan-handling=error, so a section missing here fails the build
     * instead of silently landing in memory the OS may reuse. */
    .data : ALIGN(4096) {
        *(.data .data.*)
        *(.data.rel.ro .data.rel.ro.*)
        *(.got .got.*)
        *(.got.plt)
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

    /* Non-allocated metadata, named explicitly for --orphan-handling=error. */
    .symtab 0 : { *(.symtab) }
    .strtab 0 : { *(.strtab) }
    .shstrtab 0 : { *(.shstrtab) }

    /DISCARD/ : { *(.comment) *(.note*) *(.eh_frame*) *(.debug*) *(.dynamic) *(.dynsym) *(.dynstr) *(.gnu.hash) *(.hash) *(.rela.*) }
}
