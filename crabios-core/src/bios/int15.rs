//! `INT 15h` System Services (E820 memory map, extended memory size, A20 gate).

use zerocopy::IntoBytes;

use crate::bios::e820;
use crate::bregs::Bregs;

const SMAP_SIGNATURE: u32 = 0x534D_4150; // "SMAP"

pub fn handle(regs: &mut Bregs) {
    match regs.ax() {
        // AX=E820h: Query System Address Map
        0xE820 => {
            if regs.edx != SMAP_SIGNATURE || regs.ecx < 20 {
                regs.set_cf();
                return;
            }
            let idx = regs.ebx as usize;
            let Some((entry, next)) = e820::get(idx) else {
                regs.set_cf();
                return;
            };
            let dst_phys = Bregs::far_to_phys(regs.es, regs.di());
            let bytes = entry.as_bytes();
            // SAFETY: Caller passed ES:DI buffer of at least 20 bytes.
            unsafe {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst_phys as *mut u8, bytes.len());
            }
            regs.eax = SMAP_SIGNATURE;
            regs.ebx = next as u32;
            regs.ecx = bytes.len() as u32;
            regs.clear_cf();
        }
        // AX=E801h: Get memory size for >64M configs
        0xE801 => {
            let kib = e820::extended_mem_kib_below_16m();
            regs.set_ax(kib);
            regs.set_cx(kib);
            regs.set_bx(0);
            regs.set_dx(0);
            regs.clear_cf();
        }
        // AX=2400h..2403h: A20 gate support
        0x2400 | 0x2401 => {
            regs.set_ah(0);
            regs.clear_cf();
        }
        0x2402 => {
            regs.set_ax(0x0001); // A20 enabled
            regs.clear_cf();
        }
        0x2403 => {
            regs.set_ah(0);
            regs.set_bx(0x0003); // Keyboard + port 0x92 supported
            regs.clear_cf();
        }
        _ => match regs.ah() {
            // AH=88h: Extended memory size in KiB
            0x88 => {
                regs.set_ax(e820::extended_mem_kib_below_16m());
                regs.clear_cf();
            }
            _ => {
                regs.set_ah(0x86); // Unsupported function
                regs.set_cf();
            }
        },
    }
}
