//! Installer and interface for the 16-bit real-mode BIOS shim (`shim16.S`).
//!
//! The shim is copied to the F-segment (`0xF0000`). The space after it holds
//! data that real-mode software and operating systems expect to find there:
//! copies of the ACPI RSDP and SMBIOS entry points (searched on 16-byte
//! boundaries in `0xE0000..0x100000`) and the static VBE strings / mode list.

use crate::bregs::Bregs;
use crate::platform::LegacyRegion;

/// Physical base address of the F-segment BIOS area (`0xF000:0x0000`).
pub const FSEG_BASE: u64 = 0x000F_0000;
pub const FSEG_SEG: u16 = 0xF000;
const FSEG_SIZE: usize = 0x1_0000;

/// Dedicated 64 KiB stack used during BIOS interrupt dispatch.
#[repr(C, align(16))]
struct DispatchStack([u8; 64 * 1024]);

static mut DISPATCH_STACK: DispatchStack = DispatchStack([0; 64 * 1024]);

/// Raw 16-bit shim binary assembled by `build.rs` from `src/shim16.S`.
static SHIM16_BIN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/shim16.bin"));

/// Header at offset 0 of `shim16.bin` (physical `0xF0000`).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ShimHeader {
    pub cr3: u64,
    pub dispatch_fn: u64,
    pub stack_top: u64,
    _pad: [u16; 3],
    pub idt_limit: u16,
    pub idt_base: u64,
    pub entry_int08: u16,
    pub entry_int09: u16,
    pub entry_int10: u16,
    pub entry_int11: u16,
    pub entry_int12: u16,
    pub entry_int13: u16,
    pub entry_int15: u16,
    pub entry_int16: u16,
    pub entry_int19: u16,
    pub entry_int1a: u16,
    pub entry_iret: u16,
    pub entry_irq_master: u16,
    pub entry_irq7: u16,
    pub entry_irq_slave: u16,
    pub entry_irq15: u16,
    pub boot_16_entry: u16,
}

const _: () = assert!(core::mem::offset_of!(ShimHeader, idt_limit) == 0x1E);
const _: () = assert!(core::mem::offset_of!(ShimHeader, entry_int08) == 0x28);
const _: () = assert!(core::mem::offset_of!(ShimHeader, boot_16_entry) == 0x46);

/// Static data placed after the shim in the F-segment.
#[derive(Clone, Copy, Debug, Default)]
pub struct FsegData {
    /// Offset of the NUL-terminated OEM string used by VBE `4F00h`.
    pub vbe_oem_string: u16,
    /// Offset of the VBE mode list (`[0x118, 0xFFFF]`).
    pub vbe_mode_list: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallError {
    /// The shim does not fit into the F-segment.
    TooLarge,
    /// The PML4 is above 4 GiB and unreachable from the 32-bit trampoline.
    #[cfg(target_arch = "x86_64")]
    Pml4Above4G,
    /// Data written to `0xF0000` did not read back: the F-segment is not
    /// writable RAM on this platform (provide a [`LegacyRegion`]).
    FsegNotWritable,
}

/// Bump allocator for the free space after the shim in the F-segment.
struct FsegWriter {
    next: usize,
}

impl FsegWriter {
    /// Copy `bytes` to the next `align`-aligned free F-segment offset.
    fn place(&mut self, bytes: &[u8], align: usize) -> Option<u16> {
        let off = self.next.next_multiple_of(align);
        let end = off.checked_add(bytes.len())?;
        if end > FSEG_SIZE {
            return None;
        }
        // SAFETY: `off..end` lies within the unlocked F-segment shadow RAM.
        unsafe {
            core::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                (FSEG_BASE + off as u64) as *mut u8,
                bytes.len(),
            );
        }
        self.next = end;
        Some(off as u16)
    }
}

/// Built-in F-segment control for chipsets with known PAM registers
/// (Intel Q35/ICH9 and i440FX, as emulated by QEMU).
fn builtin_pam(write: bool) {
    use crabefi_drivers::drivers::pci::{self, PciAddress};

    let host_bridge = PciAddress::new(0, 0, 0, 0);
    let vendor = pci::read_config_u16(host_bridge, 0x00);
    let device = pci::read_config_u16(host_bridge, 0x02);
    let pam0 = match (vendor, device) {
        (0x8086, 0x29C0) => 0x90, // Q35 MCH
        (0x8086, 0x1237) => 0x59, // i440FX PMC
        _ => return,
    };
    // PAM0[5:4] controls 0xF0000..0xFFFFF: 0b11 = read/write DRAM,
    // 0b01 = read-only DRAM (writes go to ROM and are dropped).
    let mode = if write { 0x30 } else { 0x10 };
    let val = pci::read_config_u8(host_bridge, pam0);
    pci::write_config_u8(host_bridge, pam0, (val & !0x30) | mode);
}

fn checksum_ok(bytes: &[u8]) -> bool {
    bytes.iter().fold(0u8, |a, &b| a.wrapping_add(b)) == 0
}

/// Read and validate an ACPI RSDP at `addr`; returns its bytes.
fn read_rsdp(addr: u64) -> Option<&'static [u8]> {
    let ptr = crate::phys_range_to_ptr(addr, 36)?;
    // SAFETY: the platform passed an RSDP address in identity-mapped memory.
    let head = unsafe { core::slice::from_raw_parts(ptr, 20) };
    if &head[..8] != b"RSD PTR " || !checksum_ok(head) {
        return None;
    }
    if head[15] >= 2 {
        // SAFETY: ACPI 2.0+ RSDPs are at least 36 bytes; length is at offset 20.
        let len = unsafe { core::ptr::read_unaligned((addr + 20) as *const u32) } as usize;
        if !(36..=64).contains(&len) {
            return None;
        }
        let full_ptr = crate::phys_range_to_ptr(addr, len)?;
        // SAFETY: `len` bytes were validated above to fit in addressable memory.
        let full = unsafe { core::slice::from_raw_parts(full_ptr, len) };
        checksum_ok(full).then_some(full)
    } else {
        Some(head)
    }
}

/// Read and validate an SMBIOS 2.x (`_SM_`) or 3.x (`_SM3_`) entry point.
fn read_smbios_entry(addr: u64) -> Option<&'static [u8]> {
    let ptr = crate::phys_range_to_ptr(addr, 32)?;
    // SAFETY: the platform passed an SMBIOS entry point in identity-mapped memory.
    let head = unsafe { core::slice::from_raw_parts(ptr, 8) };
    let len = if &head[..5] == b"_SM3_" {
        head[6] as usize
    } else if &head[..4] == b"_SM_" {
        head[5] as usize
    } else {
        return None;
    };
    if !(0x18..=0x40).contains(&len) {
        return None;
    }
    let ep_ptr = crate::phys_range_to_ptr(addr, len)?;
    // SAFETY: `len` bytes of entry point as declared by its header and range-checked.
    let ep = unsafe { core::slice::from_raw_parts(ep_ptr, len) };
    checksum_ok(ep).then_some(ep)
}

/// Optional firmware tables to expose in the F-segment.
pub struct LegacyTables {
    pub acpi_rsdp: Option<u64>,
    pub smbios_entry: Option<u64>,
}

/// Install the 16-bit BIOS shim into `0xF0000`, patch its runtime pointers,
/// copy the legacy table entry points after it, write-protect the segment
/// and return the shim header and data offsets.
pub fn install(
    #[cfg(target_arch = "x86_64")] pml4_phys: u64,
    dispatch_fn: extern "C" fn(&mut Bregs),
    legacy_region: Option<&dyn LegacyRegion>,
    tables: &LegacyTables,
) -> Result<(ShimHeader, FsegData), InstallError> {
    if SHIM16_BIN.len() > FSEG_SIZE / 2 {
        return Err(InstallError::TooLarge);
    }
    #[cfg(target_arch = "x86_64")]
    if pml4_phys > u32::MAX as u64 {
        return Err(InstallError::Pml4Above4G);
    }

    match legacy_region {
        Some(region) => region.make_fseg_writable(),
        None => builtin_pam(true),
    }

    let (idt_limit, idt_base) = crate::cpu::idt_pointer();
    let stack_top =
        (&raw mut DISPATCH_STACK as *mut u8).wrapping_add(core::mem::size_of::<DispatchStack>());

    // SAFETY: 0xF0000 is identity-mapped F-segment shadow RAM that was just
    // made writable; nothing else uses it.
    let hdr = unsafe {
        core::ptr::copy_nonoverlapping(SHIM16_BIN.as_ptr(), FSEG_BASE as *mut u8, SHIM16_BIN.len());
        let fseg = core::slice::from_raw_parts(FSEG_BASE as *const u8, SHIM16_BIN.len());
        if fseg != SHIM16_BIN {
            // Relock before returning: the embedder may keep running after
            // an install error, and must not inherit a writable F-segment.
            match legacy_region {
                Some(region) => region.make_fseg_read_only(),
                None => builtin_pam(false),
            }
            return Err(InstallError::FsegNotWritable);
        }

        let hdr = FSEG_BASE as *mut ShimHeader;
        #[cfg(target_arch = "x86_64")]
        {
            (*hdr).cr3 = pml4_phys;
        }
        (*hdr).dispatch_fn = dispatch_fn as *const () as u64;
        (*hdr).stack_top = stack_top as u64;
        (*hdr).idt_limit = idt_limit;
        (*hdr).idt_base = idt_base;
        core::ptr::read(hdr)
    };

    let mut writer = FsegWriter {
        next: SHIM16_BIN.len(),
    };
    let mut modes = [0u8; 4];
    modes[..2].copy_from_slice(&crate::bios::display::VBE_LFB_MODE.to_le_bytes());
    modes[2..].copy_from_slice(&0xFFFFu16.to_le_bytes());
    let data = FsegData {
        vbe_oem_string: writer.place(b"crabios\0", 1).unwrap_or(0),
        vbe_mode_list: writer.place(&modes, 2).unwrap_or(0),
    };

    if let Some(addr) = tables.acpi_rsdp {
        match read_rsdp(addr).and_then(|rsdp| writer.place(rsdp, 16)) {
            Some(off) => log::info!("ACPI RSDP copied to {:#x}", FSEG_BASE + off as u64),
            None => log::warn!("ACPI RSDP at {:#x} is invalid; not exposed", addr),
        }
    }
    if let Some(addr) = tables.smbios_entry {
        match read_smbios_entry(addr).and_then(|ep| writer.place(ep, 16)) {
            Some(off) => log::info!("SMBIOS entry point copied to {:#x}", FSEG_BASE + off as u64),
            None => log::warn!("SMBIOS entry point at {:#x} is invalid; not exposed", addr),
        }
    }

    match legacy_region {
        Some(region) => region.make_fseg_read_only(),
        None => builtin_pam(false),
    }

    Ok((hdr, data))
}

/// Transition from protected or long mode to 16-bit real mode and jump to
/// `0x0000:0x7C00` with `DL = boot_drive`.
pub fn jump_to_mbr(boot_drive: u8) -> ! {
    // SAFETY: `shim16` was installed at `FSEG_BASE` with a valid `boot_16_entry`.
    unsafe {
        let hdr = &*(FSEG_BASE as *const ShimHeader);
        let entry_phys = FSEG_BASE as usize + usize::from(hdr.boot_16_entry);
        let entry: extern "C" fn(u8) -> ! = core::mem::transmute(entry_phys);
        entry(boot_drive)
    }
}
