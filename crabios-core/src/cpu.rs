//! 64-bit descriptor tables used while `crabios` runs in long mode.
//!
//! [`init`] loads a GDT with the same layout as the 16-bit shim's GDT
//! (`shim16.S`) and a 64-bit IDT whose gates use the shared code selector
//! `0x18`. The shim reloads the same IDT every time it enters long mode, so a
//! CPU exception during initialization or inside a BIOS call is reported on
//! the console instead of silently triple-faulting (and resetting) the
//! machine.

use core::arch::asm;

use spin::Once;
use x86_64::registers::control::Cr2;
use x86_64::registers::segmentation::SegmentSelector;
use x86_64::structures::idt::{InterruptDescriptorTable, InterruptStackFrame, PageFaultErrorCode};

/// 64-bit code selector, identical in the payload GDT and the shim GDT.
pub const CODE64_SELECTOR: u16 = 0x18;
/// Flat data selector, identical in the payload GDT and the shim GDT.
pub const DATA_SELECTOR: u16 = 0x10;

/// Same layout as `shim_gdt` in `shim16.S`.
static GDT: [u64; 6] = [
    0x0000_0000_0000_0000, // 0x00: null
    0x00CF_9A00_0000_FFFF, // 0x08: 32-bit flat code
    0x00CF_9200_0000_FFFF, // 0x10: flat data
    0x00AF_9A00_0000_FFFF, // 0x18: 64-bit code
    0x0000_9A0F_0000_FFFF, // 0x20: 16-bit code, base 0xF0000
    0x0000_9200_0000_FFFF, // 0x28: 16-bit data, base 0
];

#[repr(C, packed)]
struct DescriptorPointer {
    limit: u16,
    base: u64,
}

static IDT: Once<InterruptDescriptorTable> = Once::new();

/// Load the `crabios` GDT and IDT on the current CPU.
pub fn init() {
    load_gdt();
    let idt = IDT.call_once(build_idt);
    idt.load();
}

/// `(limit, base)` of the 64-bit IDT, for the shim header.
pub fn idt_pointer() -> (u16, u64) {
    let idt = IDT.call_once(build_idt);
    (
        (core::mem::size_of::<InterruptDescriptorTable>() - 1) as u16,
        idt as *const InterruptDescriptorTable as u64,
    )
}

fn load_gdt() {
    let ptr = DescriptorPointer {
        limit: (core::mem::size_of_val(&GDT) - 1) as u16,
        base: GDT.as_ptr() as u64,
    };
    // SAFETY: `GDT` is a valid static descriptor table whose 0x18/0x10
    // entries are 64-bit code/flat data, so reloading CS/DS/ES/SS with them
    // keeps the current execution environment intact.
    unsafe {
        asm!(
            "lgdt [{ptr}]",
            "push {cs}",
            "lea {tmp}, [rip + 2f]",
            "push {tmp}",
            "retfq",
            "2:",
            "mov ds, {ds:x}",
            "mov es, {ds:x}",
            "mov ss, {ds:x}",
            "mov fs, {ds:x}",
            "mov gs, {ds:x}",
            ptr = in(reg) &ptr,
            cs = in(reg) CODE64_SELECTOR as u64,
            ds = in(reg) DATA_SELECTOR as u64,
            tmp = lateout(reg) _,
        );
    }
}

macro_rules! set {
    ($entry:expr, $handler:expr) => {{
        let opts = $entry.set_handler_fn($handler);
        // SAFETY: `CODE64_SELECTOR` is a valid 64-bit code segment in both
        // the payload GDT (`GDT`) and the shim GDT.
        unsafe {
            opts.set_code_selector(SegmentSelector(CODE64_SELECTOR));
        }
    }};
}

fn build_idt() -> InterruptDescriptorTable {
    let mut idt = InterruptDescriptorTable::new();
    set!(idt.divide_error, divide_error);
    set!(idt.debug, debug);
    set!(idt.non_maskable_interrupt, nmi);
    set!(idt.breakpoint, breakpoint);
    set!(idt.overflow, overflow);
    set!(idt.bound_range_exceeded, bound_range);
    set!(idt.invalid_opcode, invalid_opcode);
    set!(idt.device_not_available, device_not_available);
    set!(idt.double_fault, double_fault);
    set!(idt.invalid_tss, invalid_tss);
    set!(idt.segment_not_present, segment_not_present);
    set!(idt.stack_segment_fault, stack_segment_fault);
    set!(idt.general_protection_fault, general_protection);
    set!(idt.page_fault, page_fault);
    set!(idt.x87_floating_point, x87_fp);
    set!(idt.alignment_check, alignment_check);
    set!(idt.machine_check, machine_check);
    set!(idt.simd_floating_point, simd_fp);
    set!(idt.virtualization, virtualization);
    set!(idt.cp_protection_exception, control_protection);
    for entry in idt.slice_mut(32..) {
        set!(entry, unexpected_interrupt);
    }
    idt
}

/// Report an unrecoverable CPU exception and stop this CPU.
fn fatal(name: &str, frame: &InterruptStackFrame, error_code: Option<u64>) -> ! {
    log::error!(
        "FATAL CPU exception {} at {:#x} (cs={:#x} rflags={:#x} rsp={:#x} error={:?} cr2={:#x})",
        name,
        frame.instruction_pointer.as_u64(),
        frame.code_segment.0,
        frame.cpu_flags.bits(),
        frame.stack_pointer.as_u64(),
        error_code,
        Cr2::read_raw(),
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

macro_rules! fatal_handler {
    ($name:ident, $label:literal) => {
        extern "x86-interrupt" fn $name(frame: InterruptStackFrame) {
            fatal($label, &frame, None)
        }
    };
    ($name:ident, $label:literal, code) => {
        extern "x86-interrupt" fn $name(frame: InterruptStackFrame, code: u64) {
            fatal($label, &frame, Some(code))
        }
    };
}

fatal_handler!(divide_error, "#DE divide error");
fatal_handler!(debug, "#DB debug");
fatal_handler!(breakpoint, "#BP breakpoint");
fatal_handler!(overflow, "#OF overflow");
fatal_handler!(bound_range, "#BR bound range exceeded");
fatal_handler!(invalid_opcode, "#UD invalid opcode (Rust abort / panic)");
fatal_handler!(device_not_available, "#NM device not available");
fatal_handler!(invalid_tss, "#TS invalid TSS", code);
fatal_handler!(segment_not_present, "#NP segment not present", code);
fatal_handler!(stack_segment_fault, "#SS stack-segment fault", code);
fatal_handler!(general_protection, "#GP general protection", code);
fatal_handler!(x87_fp, "#MF x87 floating point");
fatal_handler!(alignment_check, "#AC alignment check", code);
fatal_handler!(simd_fp, "#XM SIMD floating point");
fatal_handler!(virtualization, "#VE virtualization");
fatal_handler!(control_protection, "#CP control protection", code);

extern "x86-interrupt" fn page_fault(frame: InterruptStackFrame, code: PageFaultErrorCode) {
    fatal("#PF page fault", &frame, Some(code.bits()))
}

extern "x86-interrupt" fn double_fault(frame: InterruptStackFrame, code: u64) -> ! {
    fatal("#DF double fault", &frame, Some(code))
}

extern "x86-interrupt" fn machine_check(frame: InterruptStackFrame) -> ! {
    fatal("#MC machine check", &frame, None)
}

extern "x86-interrupt" fn nmi(_frame: InterruptStackFrame) {
    log::warn!("NMI received in long mode (ignored)");
}

extern "x86-interrupt" fn unexpected_interrupt(_frame: InterruptStackFrame) {
    // Interrupts are disabled in long mode; this only fires for a stray
    // `int n` or a misrouted interrupt. Nothing to acknowledge.
    log::warn!("Unexpected interrupt in long mode (ignored)");
}
