//! Descriptor tables for the flat 32-bit protected-mode BIOS runtime.

use core::arch::{asm, global_asm};

use spin::Once;

// Same layout as `shim_gdt` in `shim16.S` and `cpu.rs`.
const CODE_SELECTOR: u16 = 0x08;
const DATA_SELECTOR: u16 = 0x10;
static GDT: [u64; 6] = [
    0x0000_0000_0000_0000, // 0x00: null
    0x00CF_9A00_0000_FFFF, // 0x08: 32-bit flat code
    0x00CF_9200_0000_FFFF, // 0x10: flat data
    0x00AF_9A00_0000_FFFF, // 0x18: 64-bit code (unused in 32-bit mode)
    0x0000_9A0F_0000_FFFF, // 0x20: 16-bit code, base 0xF0000
    0x0000_9200_0000_FFFF, // 0x28: 16-bit data, base 0
];

#[repr(C, packed)]
struct DescriptorPointer {
    limit: u16,
    base: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Gate {
    offset_low: u16,
    selector: u16,
    attributes: u16,
    offset_high: u16,
}

impl Gate {
    fn interrupt(handler: u32) -> Self {
        Self {
            offset_low: handler as u16,
            selector: CODE_SELECTOR,
            attributes: 0x8e00, // present, ring 0, 32-bit interrupt gate
            offset_high: (handler >> 16) as u16,
        }
    }
}

static IDT: Once<[Gate; 256]> = Once::new();

unsafe extern "C" {
    static pm_exception_entries: [u32; 32];
    fn pm_ignore_interrupt();
}

fn idt() -> &'static [Gate; 256] {
    IDT.call_once(|| {
        let mut table = [Gate::interrupt(pm_ignore_interrupt as *const () as u32); 256];
        // SAFETY: the assembly defines a static array of 32 entry addresses.
        for (i, &entry) in unsafe { &pm_exception_entries }.iter().enumerate() {
            table[i] = Gate::interrupt(entry);
        }
        table
    })
}

/// `(limit, base)` of the protected-mode IDT, for the shim header.
pub fn idt_pointer() -> (u16, u64) {
    let idt = idt();
    (
        (core::mem::size_of_val(idt) - 1) as u16,
        idt.as_ptr() as u64,
    )
}

/// Load the protected-mode GDT and IDT on the current CPU.
pub fn init() {
    let (limit, base) = idt_pointer();
    let idtr = DescriptorPointer {
        limit,
        base: base as u32,
    };
    let gdtr = DescriptorPointer {
        limit: (core::mem::size_of_val(&GDT) - 1) as u16,
        base: GDT.as_ptr() as u32,
    };
    // SAFETY: both tables are static; the new segments still map flat CPL0.
    unsafe {
        asm!(
            "lgdt ({gdtr})",
            "pushl ${cs}",
            "pushl $2f",
            "lretl",
            "2:",
            "movw {ds:x}, %ds",
            "movw {ds:x}, %es",
            "movw {ds:x}, %ss",
            "movw {ds:x}, %fs",
            "movw {ds:x}, %gs",
            "lidt ({idtr})",
            gdtr = in(reg) &gdtr,
            idtr = in(reg) &idtr,
            cs = const CODE_SELECTOR,
            ds = in(reg) DATA_SELECTOR,
            options(att_syntax),
        );
    }
}

/// Hardware frame plus the vector/error code normalized by the entry stubs.
#[repr(C)]
struct ExceptionFrame {
    vector: u32,
    error: u32,
    ip: u32,
    cs: u32,
    flags: u32,
}

extern "C" fn fatal(frame: &ExceptionFrame) -> ! {
    let cr2: u32;
    // SAFETY: reading CR2 at CPL0 has no side effects.
    unsafe { asm!("mov {}, cr2", out(reg) cr2, options(nomem, nostack, preserves_flags)) };
    log::error!(
        "FATAL CPU exception #{:02x} at {:#x} (cs={:#x} eflags={:#x} error={:#x} cr2={:#x})",
        frame.vector,
        frame.ip,
        frame.cs,
        frame.flags,
        frame.error,
        cr2,
    );
    halt_forever()
}

/// Disable interrupts and halt this CPU forever.
pub fn halt_forever() -> ! {
    loop {
        // SAFETY: `cli; hlt` only stops the current CPU.
        unsafe { asm!("cli", "hlt", options(nomem, nostack)) };
    }
}

global_asm!(
    r#"
.section .text.pm_exception, "ax"
.macro exception vector
.Lpm_exception_\vector:
    .if \vector != 8 && \vector != 10 && \vector != 11 && \vector != 12 && \vector != 13 && \vector != 14 && \vector != 17 && \vector != 21 && \vector != 29 && \vector != 30
        push 0
    .endif
    push \vector
    jmp .Lpm_fatal
    .pushsection .rodata.pm_exception_entries, "a"
    .long .Lpm_exception_\vector
    .popsection
.endm

.section .rodata.pm_exception_entries, "a"
.balign 4
.global pm_exception_entries
.hidden pm_exception_entries
pm_exception_entries:
.previous
.irp vector,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    exception \vector
.endr

.Lpm_fatal:
    cld
    mov eax, esp
    and esp, -16
    sub esp, 12
    push eax
    call {fatal}

.global pm_ignore_interrupt
.hidden pm_ignore_interrupt
pm_ignore_interrupt:
    iretd
"#,
    fatal = sym fatal,
);
