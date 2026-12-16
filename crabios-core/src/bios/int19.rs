//! `INT 19h` Bootstrap Loader — loads the MBR (LBA 0) of the first bootable
//! BIOS drive to `0x0000:0x7C00` and jumps to it in real mode.

use crabefi_drivers::time::Timeout;
use spin::Once;

use crate::bios::{display, int13, kbd};
use crate::platform::ResetHandler;
use crate::shim16;

const MBR_LOAD_ADDR: u64 = 0x0000_7C00;
/// How long to wait for a key before resetting when nothing is bootable.
const NO_BOOT_RESET_DELAY_MS: u64 = 60_000;

static RESET: Once<&'static dyn ResetHandler> = Once::new();

pub fn set_reset_handler(reset: &'static dyn ResetHandler) {
    RESET.call_once(|| reset);
}

/// `INT 19h` from software: boot again from the first bootable drive.
pub fn boot() -> ! {
    boot_first_disk()
}

/// Boot the first BIOS hard drive (`0x80..`) with a valid MBR signature.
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
            log::info!("Drive {:#04x}: no boot signature ({:#06x})", drive, sig);
            continue;
        }

        log::info!("Booting from drive {:#04x}...", drive);
        enable_keyboard_irq();
        shim16::jump_to_mbr(drive);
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

fn no_bootable_device() -> ! {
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
