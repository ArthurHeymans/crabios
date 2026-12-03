//! `INT 15h` System Services (E820 memory map, extended memory size, A20 gate).

use zerocopy::IntoBytes;

use crate::bios::e820;
use crate::bregs::Bregs;

const SMAP_SIGNATURE: u32 = 0x534D_4150; // "SMAP"
/// Port 0x92 fast-A20 bit, as saved in [`Bregs::a20`].
const A20_BIT: u16 = 0x0002;

pub fn handle(regs: &mut Bregs) {
    match regs.ax() {
        // AX=E820h: Query System Address Map.
        0xE820 => {
            if regs.edx != SMAP_SIGNATURE || regs.ecx < 20 {
                regs.set_ah(0x86);
                regs.set_cf();
                return;
            }
            let Some((entry, next)) = e820::get(regs.ebx as usize) else {
                regs.set_ah(0x86);
                regs.set_cf();
                return;
            };
            let dst_phys = Bregs::far_to_phys(regs.es, regs.di());
            let bytes = entry.as_bytes();
            // SAFETY: the caller passed an ES:DI buffer of at least ECX >= 20 bytes.
            unsafe {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst_phys as *mut u8, bytes.len());
            }
            regs.eax = SMAP_SIGNATURE;
            regs.ebx = next as u32;
            regs.ecx = bytes.len() as u32;
            regs.clear_cf();
        }
        // AX=E801h: AX/CX = KiB between 1 and 16 MiB, BX/DX = 64 KiB blocks
        // above 16 MiB (contiguous RAM only).
        0xE801 => {
            let (low_kib, high_blocks) = e820::e801_sizes();
            regs.set_ax(low_kib);
            regs.set_cx(low_kib);
            regs.set_bx(high_blocks);
            regs.set_dx(high_blocks);
            regs.clear_cf();
        }
        // AX=2400h/2401h: Disable/enable A20. The shim keeps A20 enabled
        // while crabios runs and applies the requested state on return.
        0x2400 | 0x2401 => {
            if regs.ax() == 0x2401 {
                regs.a20 |= A20_BIT;
            } else {
                regs.a20 &= !A20_BIT;
            }
            regs.set_ah(0);
            regs.clear_cf();
        }
        // AX=2402h: A20 status.
        0x2402 => {
            regs.set_al((regs.a20 & A20_BIT != 0) as u8);
            regs.set_ah(0);
            regs.clear_cf();
        }
        // AX=2403h: A20 support (port 0x92 only).
        0x2403 => {
            regs.set_ah(0);
            regs.set_bx(0x0002);
            regs.clear_cf();
        }
        _ => match regs.ah() {
            // AH=88h: Contiguous extended memory above 1 MiB in KiB.
            0x88 => {
                regs.set_ax(e820::ext_mem_kib());
                regs.clear_cf();
            }
            _ => {
                regs.set_ah(0x86); // unsupported function
                regs.set_cf();
            }
        },
    }
}
