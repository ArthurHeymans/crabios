//! Legacy 8259 PIC and 8254 PIT setup for real-mode software.
//!
//! coreboot (and other firmware) commonly leaves the PICs at protected-mode
//! vectors (`0x20`/`0x28`) with every IRQ masked. Real-mode software expects
//! IRQ0..7 at `INT 08h..0Fh`, IRQ8..15 at `INT 70h..77h`, and an 18.2 Hz
//! timer driving the BDA tick counter. With a local APIC, the 8259 output
//! only reaches the CPU through LINT0 in "virtual wire" mode.

use core::arch::asm;

use crabefi_drivers::arch::x86::io;

const PIC1_CMD: u16 = 0x20;
const PIC1_DATA: u16 = 0x21;
const PIC2_CMD: u16 = 0xA0;
const PIC2_DATA: u16 = 0xA1;
const PIT_CH0: u16 = 0x40;
const PIT_MODE: u16 = 0x43;

/// Real-mode vector bases.
pub const MASTER_BASE: u8 = 0x08;
pub const SLAVE_BASE: u8 = 0x70;

/// IRQs left unmasked: 0 (timer), 1 (keyboard) and 2 (cascade).
const MASTER_MASK: u8 = !0b0000_0111;
const SLAVE_MASK: u8 = 0xFF;

/// Remap both PICs to the real-mode vectors and program PIT channel 0 for
/// the standard 18.2 Hz tick. Call with interrupts disabled.
pub fn init() {
    // SAFETY: standard 8259/8254 I/O ports; interrupts are disabled.
    unsafe {
        io::outb(PIC1_CMD, 0x11); // ICW1: edge, cascade, ICW4 needed
        io::outb(PIC2_CMD, 0x11);
        io::outb(PIC1_DATA, MASTER_BASE); // ICW2: vector base
        io::outb(PIC2_DATA, SLAVE_BASE);
        io::outb(PIC1_DATA, 0x04); // ICW3: slave on IRQ2
        io::outb(PIC2_DATA, 0x02); // ICW3: cascade identity
        io::outb(PIC1_DATA, 0x01); // ICW4: 8086 mode
        io::outb(PIC2_DATA, 0x01);
        io::outb(PIC1_DATA, MASTER_MASK);
        io::outb(PIC2_DATA, SLAVE_MASK);

        // Channel 0, lobyte/hibyte, mode 2 (rate generator), divisor 65536.
        io::outb(PIT_MODE, 0x34);
        io::outb(PIT_CH0, 0x00);
        io::outb(PIT_CH0, 0x00);
    }
    enable_virtual_wire();
}

const IA32_APIC_BASE: u32 = 0x1B;
const APIC_GLOBAL_ENABLE: u64 = 1 << 11;
const APIC_X2APIC_ENABLE: u64 = 1 << 10;
const LVT_EXTINT: u32 = 0x700; // ExtINT, edge, unmasked
const LVT_NMI: u32 = 0x400; // NMI, unmasked
const SPIV_ENABLE: u32 = 1 << 8;

fn rdmsr(msr: u32) -> u64 {
    let (lo, hi): (u32, u32);
    // SAFETY: callers check for local APIC/MSR support on 32-bit CPUs.
    unsafe { asm!("rdmsr", in("ecx") msr, out("eax") lo, out("edx") hi, options(nomem, nostack)) };
    ((hi as u64) << 32) | lo as u64
}

fn wrmsr(msr: u32, val: u64) {
    // SAFETY: only called for local APIC MSRs in x2APIC mode.
    unsafe {
        asm!("wrmsr", in("ecx") msr, in("eax") val as u32, in("edx") (val >> 32) as u32, options(nomem, nostack))
    };
}

/// Route the 8259 output to the CPU (local APIC LINT0 = ExtINT, LINT1 =
/// NMI), as real-mode software expects. Firmware such as coreboot may leave
/// LINT0 masked. The real-mode shim gates chipset NMI via CMOS port 0x70
/// across mode switches.
fn enable_virtual_wire() {
    #[cfg(target_arch = "x86")]
    {
        let features = core::arch::x86::__cpuid(1).edx;
        let apic_and_msr = (1 << 9) | (1 << 5);
        if features & apic_and_msr != apic_and_msr {
            return;
        }
    }
    let base = rdmsr(IA32_APIC_BASE);
    if base & APIC_GLOBAL_ENABLE == 0 {
        return; // APIC disabled: the 8259 drives INTR directly.
    }
    if base & APIC_X2APIC_ENABLE != 0 {
        wrmsr(0x80F, rdmsr(0x80F) | SPIV_ENABLE as u64);
        wrmsr(0x835, LVT_EXTINT as u64);
        wrmsr(0x836, LVT_NMI as u64);
        return;
    }
    let mmio = base & 0x000F_FFFF_FFFF_F000;
    if !crate::phys_range_fits(mmio, 0x1000) {
        log::warn!("Local APIC is outside the addressable range");
        return;
    }
    // SAFETY: the xAPIC register page is identity-mapped MMIO.
    unsafe {
        let reg = |off: u64| (mmio + off) as *mut u32;
        let spiv = core::ptr::read_volatile(reg(0xF0));
        core::ptr::write_volatile(reg(0xF0), spiv | SPIV_ENABLE);
        core::ptr::write_volatile(reg(0x350), LVT_EXTINT);
        core::ptr::write_volatile(reg(0x360), LVT_NMI);
    }
}

/// Non-specific end-of-interrupt to the master PIC.
pub fn eoi_master() {
    // SAFETY: OCW2 non-specific EOI.
    unsafe { io::outb(PIC1_CMD, 0x20) };
}
