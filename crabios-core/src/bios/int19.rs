//! `INT 19h` Bootstrap Loader — loads the MBR (LBA 0) to `0x0000:0x7C00`,
//! verifies the `0x55 0xAA` signature, and transitions to 16-bit Real Mode.

use crate::bios::int13;
use crate::shim16;

const MBR_LOAD_ADDR: u64 = 0x0000_7C00;

/// Attempt to boot from the first bootable BIOS hard drive (`0x80..`).
pub fn boot_first_disk() -> ! {
    let count = int13::drive_count();
    log::info!("INT 19h: Scanning {} BIOS hard drive(s) for MBR...", count);

    for idx in 0..count {
        let drive = 0x80 + idx;
        if let Err(err) = int13::read_lba(drive, 0, 1, MBR_LOAD_ADDR) {
            log::warn!(
                "Drive {:#04x}: failed to read LBA 0 (err={:#04x})",
                drive,
                err
            );
            continue;
        }

        // SAFETY: `0x7C00..0x7E00` holds the 512-byte sector just loaded.
        let sig = unsafe { core::ptr::read_unaligned((MBR_LOAD_ADDR + 510) as *const u16) };
        if sig != 0xAA55 {
            log::info!(
                "Drive {:#04x}: no boot signature (got {:#06x}, expected 0xaa55)",
                drive,
                sig
            );
            continue;
        }

        log::info!(
            "Booting from drive {:#04x} (jumping to 0x0000:0x7C00 in 16-bit Real Mode)...",
            drive
        );
        shim16::jump_to_mbr(drive);
    }

    log::error!("No bootable MBR disk found. Halting.");
    loop {
        crabefi_drivers::arch::halt();
    }
}
