//! `INT 19h` Bootstrap Loader — loads the MBR (LBA 0) of a bootable BIOS
//! drive to `0x0000:0x7C00` and jumps to it in real mode.

use crabefi_drivers::time::Timeout;
use spin::Once;

use crate::bios::{display, int13, kbd};
use crate::platform::ResetHandler;
use crate::shim16;

const MBR_LOAD_ADDR: u64 = 0x0000_7C00;
const SECTOR: usize = 512;
/// Bytes before the MBR partition table (disk signature onwards) that hold
/// boot code.
const BOOT_CODE: usize = 440;
/// How long to wait for a key before resetting when nothing is bootable.
const NO_BOOT_RESET_DELAY_MS: u64 = 60_000;

/// Boot loaders recognised by a name they carry in their first sector.
const LOADERS: &[&str] = &["GRUB", "SYSLINUX", "EXTLINUX", "ISOLINUX"];

static RESET: Once<&'static dyn ResetHandler> = Once::new();

pub fn set_reset_handler(reset: &'static dyn ResetHandler) {
    RESET.call_once(|| reset);
}

/// Why a BIOS drive did not boot.
#[derive(Debug)]
pub enum MbrBootFailure {
    /// `INT 13h` status of the failed sector 0 read.
    Read(u8),
    /// Sector 0 has no boot signature or no boot code.
    NotBootable,
}

impl core::fmt::Display for MbrBootFailure {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Read(status) => write!(f, "disk read failed (status {status:#04x})"),
            Self::NotBootable => f.write_str("no boot code"),
        }
    }
}

/// What sector 0 of a drive can boot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootSector {
    /// Boot signature and boot code; the loader's name if recognised.
    Code(Option<&'static str>),
    /// No signature, or a signature over an all-zero code area (the
    /// protective MBR of a GPT disk without legacy boot code).
    NotBootable,
}

impl BootSector {
    pub fn classify(sector: &[u8; SECTOR]) -> Self {
        let signed = sector[510..] == [0x55, 0xAA];
        let code = &sector[..BOOT_CODE];
        if !signed || code.iter().all(|&b| b == 0) {
            return Self::NotBootable;
        }
        let loader = LOADERS.iter().copied().find(|name| {
            (0..SECTOR).any(|i| {
                sector
                    .get(i..)
                    .is_some_and(|s| s.starts_with(name.as_bytes()))
            })
        });
        Self::Code(loader)
    }
}

/// Read sector 0 of `drive` to `0x7C00` and classify it.
fn load_sector0(drive: u8) -> Result<BootSector, MbrBootFailure> {
    int13::read_lba(drive, 0, 1, MBR_LOAD_ADDR).map_err(MbrBootFailure::Read)?;
    // SAFETY: `0x7C00..0x7E00` holds the 512-byte sector just loaded.
    let sector = unsafe { &*(MBR_LOAD_ADDR as *const [u8; SECTOR]) };
    Ok(BootSector::classify(sector))
}

/// Classify sector 0 of `drive`; `None` if it cannot be read.
pub fn probe(drive: u8) -> Option<BootSector> {
    load_sector0(drive)
        .inspect_err(|e| log::warn!("Drive {:#04x}: {}", drive, e))
        .ok()
}

/// Boot `drive`. Returns only if its sector 0 cannot be read or booted.
pub fn boot_drive(drive: u8) -> MbrBootFailure {
    match load_sector0(drive) {
        Ok(BootSector::Code(_)) => {
            log::info!("Booting from drive {:#04x}...", drive);
            enable_keyboard_irq();
            shim16::jump_to_mbr(drive)
        }
        Ok(BootSector::NotBootable) => MbrBootFailure::NotBootable,
        Err(e) => e,
    }
}

/// `INT 19h` from software: boot again from the first bootable drive.
pub fn boot() -> ! {
    let count = int13::drive_count();
    log::info!("INT 19h: Scanning {} BIOS hard drive(s) for MBR...", count);
    for drive in (0..count).map(|idx| 0x80 + idx) {
        let failure = boot_drive(drive);
        log::info!("Drive {:#04x}: {}", drive, failure);
    }
    no_bootable_device()
}

/// The PS/2 driver polls with IRQ1 off in the i8042. Real-mode software
/// gets keys through `INT 09h`, as on any PC BIOS, so finish the keyboard
/// reset (its replies would otherwise reach the loader as keys or eat the
/// first real key) and turn IRQ1 on before handing over.
fn enable_keyboard_irq() {
    crabefi_drivers::drivers::keyboard_common::wait_until_settled();
    crabefi_drivers::drivers::keyboard::cleanup();
}

fn show(msg: &str) {
    for b in msg.bytes() {
        display::teletype(b);
    }
}

pub fn no_bootable_device() -> ! {
    log::error!("No bootable device found.");
    show("No bootable device.\r\n");
    let Some(reset) = RESET.get() else {
        show("System halted.\r\n");
        crate::cpu::halt_forever();
    };
    show("Press any key to reboot (or wait 60 seconds).\r\n");
    let deadline = Timeout::from_ms(NO_BOOT_RESET_DELAY_MS);
    let mut seg = kbd::PhysSeg40;
    while !deadline.is_expired() {
        kbd::poll_devices();
        if kbd::pop(&mut seg).is_some() {
            break;
        }
        core::hint::spin_loop();
    }
    log::info!("Resetting...");
    reset.reset()
}
