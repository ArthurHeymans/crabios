SECTIONS {
    . = 0x0000;
    .text : {
        *(.shim16.header)
        *(.text .text.*)
        *(.rodata .rodata.*)
    }
    /DISCARD/ : { *(.comment) *(.note*) *(.eh_frame*) }
}
