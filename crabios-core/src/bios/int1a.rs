//! `INT 1Ah` Time-of-Day, RTC (CMOS) and PCI BIOS services.

use crabefi_drivers::arch::x86::io;
use crabefi_drivers::drivers::pci::{self, PciAddress};

use crate::bregs::Bregs;

const BDA_TICKS_PHYS: u64 = 0x0000_046C;
const BDA_MIDNIGHT_PHYS: u64 = 0x0000_0470;

pub fn handle(regs: &mut Bregs) {
    if regs.ah() == 0xB1 {
        return pci_bios(regs);
    }
    match regs.ah() {
        // AH=00h: Get tick count; AL = midnight flag (cleared on read).
        0x00 => {
            // SAFETY: BDA tick counter (0x46C) and midnight flag (0x470).
            let (ticks, midnight) = unsafe {
                let t = core::ptr::read_volatile(BDA_TICKS_PHYS as *const u32);
                let m = core::ptr::read_volatile(BDA_MIDNIGHT_PHYS as *const u8);
                core::ptr::write_volatile(BDA_MIDNIGHT_PHYS as *mut u8, 0);
                (t, m)
            };
            regs.set_cx((ticks >> 16) as u16);
            regs.set_dx(ticks as u16);
            regs.set_al(midnight);
            regs.clear_cf();
        }
        // AH=01h: Set tick count.
        0x01 => {
            let ticks = ((regs.cx() as u32) << 16) | (regs.dx() as u32);
            // SAFETY: as above.
            unsafe {
                core::ptr::write_volatile(BDA_TICKS_PHYS as *mut u32, ticks);
                core::ptr::write_volatile(BDA_MIDNIGHT_PHYS as *mut u8, 0);
            }
            regs.clear_cf();
        }
        // AH=02h: Read RTC time (CH=hours, CL=minutes, DH=seconds BCD, DL=DST).
        0x02 => match rtc_read(&[0x04, 0x02, 0x00]) {
            Some([h, m, s]) => {
                regs.set_ch(h);
                regs.set_cl(m);
                regs.set_dh(s);
                regs.set_dl(cmos_read(0x0B) & 0x01);
                regs.clear_cf();
            }
            None => regs.set_cf(),
        },
        // AH=03h: Set RTC time.
        0x03 => {
            rtc_write(&[(0x04, regs.ch()), (0x02, regs.cl()), (0x00, regs.dh())]);
            regs.clear_cf();
        }
        // AH=04h: Read RTC date (CH=century, CL=year, DH=month, DL=day, BCD).
        0x04 => match rtc_read(&[0x32, 0x09, 0x08, 0x07]) {
            Some([c, y, mo, d]) => {
                // Some RTCs have no century register; assume 20xx then.
                regs.set_ch(if c == 0x19 || c == 0x20 || c == 0x21 {
                    c
                } else {
                    0x20
                });
                regs.set_cl(y);
                regs.set_dh(mo);
                regs.set_dl(d);
                regs.clear_cf();
            }
            None => regs.set_cf(),
        },
        // AH=05h: Set RTC date.
        0x05 => {
            rtc_write(&[
                (0x32, regs.ch()),
                (0x09, regs.cl()),
                (0x08, regs.dh()),
                (0x07, regs.dl()),
            ]);
            regs.clear_cf();
        }
        other => {
            log::debug!("INT 1Ah unhandled AH={:#04x}", other);
            regs.set_cf();
        }
    }
}

fn cmos_read(reg: u8) -> u8 {
    // SAFETY: The shim has gated NMI. Keep it gated when selecting the
    // register; the shim restores the caller's CMOS port state on return.
    unsafe {
        io::outb(0x70, reg | 0x80);
        io::inb(0x71)
    }
}

fn cmos_write(reg: u8, val: u8) {
    // SAFETY: as above.
    unsafe {
        io::outb(0x70, reg | 0x80);
        io::outb(0x71, val);
    }
}

fn bin_to_bcd(v: u8) -> u8 {
    ((v / 10) << 4) | (v % 10)
}

fn bcd_to_bin(v: u8) -> u8 {
    (v >> 4) * 10 + (v & 0x0F)
}

/// Read RTC registers as BCD, retrying until no update was in progress.
fn rtc_read<const N: usize>(regs: &[u8; N]) -> Option<[u8; N]> {
    let binary = cmos_read(0x0B) & 0x04 != 0;
    for _ in 0..10_000 {
        if cmos_read(0x0A) & 0x80 != 0 {
            continue; // update in progress
        }
        let vals = regs.map(cmos_read);
        if cmos_read(0x0A) & 0x80 == 0 {
            return Some(if binary { vals.map(bin_to_bcd) } else { vals });
        }
    }
    None
}

/// Write BCD values to RTC registers, halting updates while writing.
fn rtc_write(values: &[(u8, u8)]) {
    let status_b = cmos_read(0x0B);
    let binary = status_b & 0x04 != 0;
    cmos_write(0x0B, status_b | 0x80);
    for &(reg, bcd) in values {
        cmos_write(reg, if binary { bcd_to_bin(bcd) } else { bcd });
    }
    cmos_write(0x0B, status_b);
}

// ---------------------------------------------------------------------------
// PCI BIOS (AX=B1xxh)
// ---------------------------------------------------------------------------

const PCI_SUCCESSFUL: u8 = 0x00;
const PCI_FUNC_NOT_SUPPORTED: u8 = 0x81;
const PCI_DEVICE_NOT_FOUND: u8 = 0x86;
const PCI_BAD_REGISTER: u8 = 0x87;

fn pci_finish(regs: &mut Bregs, status: u8) {
    regs.set_ah(status);
    if status == PCI_SUCCESSFUL {
        regs.clear_cf();
    } else {
        regs.set_cf();
    }
}

fn bdf(regs: &Bregs) -> PciAddress {
    let devfn = regs.bl();
    PciAddress::new(0, regs.bh(), devfn >> 3, devfn & 7)
}

/// Find the `index`-th segment-0 device matching `pred`; returns (bus, devfn).
fn find_device(index: u16, pred: impl Fn(&pci::PciDevice) -> bool) -> Option<(u8, u8)> {
    pci::with_devices(|devs| {
        devs.iter()
            .filter(|d| d.address.segment() == 0 && pred(d))
            .nth(index as usize)
            .map(|d| {
                let a = d.address;
                (a.bus(), (a.device() << 3) | a.function())
            })
    })
}

fn pci_bios(regs: &mut Bregs) {
    match regs.al() {
        // B101h: Installation check.
        0x01 => {
            let last_bus = pci::with_devices(|devs| {
                devs.iter()
                    .filter(|d| d.address.segment() == 0)
                    .map(|d| d.address.bus())
                    .max()
                    .unwrap_or(0)
            });
            regs.set_al(0x01); // configuration mechanism #1
            regs.set_bx(0x0210); // PCI 2.10
            regs.set_cl(last_bus);
            regs.edx = 0x2049_4350; // "PCI "
            regs.edi = 0; // no protected-mode entry point
            pci_finish(regs, PCI_SUCCESSFUL);
        }
        // B102h: Find device (CX=device, DX=vendor, SI=index).
        0x02 => {
            if regs.dx() == 0xFFFF {
                return pci_finish(regs, PCI_BAD_REGISTER);
            }
            let (dev, ven) = (regs.cx(), regs.dx());
            match find_device(regs.si(), |d| d.device_id == dev && d.vendor_id == ven) {
                Some((bus, devfn)) => {
                    regs.set_bh(bus);
                    regs.set_bl(devfn);
                    pci_finish(regs, PCI_SUCCESSFUL);
                }
                None => pci_finish(regs, PCI_DEVICE_NOT_FOUND),
            }
        }
        // B103h: Find class code (ECX[23:0], SI=index).
        0x03 => {
            let class = regs.ecx & 0x00FF_FFFF;
            let matches = |d: &pci::PciDevice| {
                ((d.class_code as u32) << 16) | ((d.subclass as u32) << 8) | d.prog_if as u32
                    == class
            };
            match find_device(regs.si(), matches) {
                Some((bus, devfn)) => {
                    regs.set_bh(bus);
                    regs.set_bl(devfn);
                    pci_finish(regs, PCI_SUCCESSFUL);
                }
                None => pci_finish(regs, PCI_DEVICE_NOT_FOUND),
            }
        }
        // B108h..B10Dh: Config space read/write (BH=bus, BL=devfn, DI=register).
        op @ 0x08..=0x0D => {
            let reg = regs.di();
            let width = match op {
                0x08 | 0x0B => 1,
                0x09 | 0x0C => 2,
                _ => 4,
            };
            if reg > 0xFF || !reg.is_multiple_of(width) {
                return pci_finish(regs, PCI_BAD_REGISTER);
            }
            let addr = bdf(regs);
            let result = match op {
                0x08 => pci::try_read_config_u8(addr, reg).map(|v| regs.set_cl(v)),
                0x09 => pci::try_read_config_u16(addr, reg).map(|v| regs.set_cx(v)),
                0x0A => pci::try_read_config_u32(addr, reg).map(|v| regs.ecx = v),
                0x0B => pci::try_write_config_u8(addr, reg, regs.cl()),
                0x0C => pci::try_write_config_u16(addr, reg, regs.cx()),
                _ => pci::try_write_config_u32(addr, reg, regs.ecx),
            };
            let status = match result {
                Ok(()) => PCI_SUCCESSFUL,
                Err(_) => PCI_BAD_REGISTER,
            };
            pci_finish(regs, status);
        }
        other => {
            log::debug!("PCI BIOS unhandled AL={:#04x}", other);
            pci_finish(regs, PCI_FUNC_NOT_SUPPORTED);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bcd_round_trip() {
        for v in 0..100u8 {
            assert_eq!(bcd_to_bin(bin_to_bcd(v)), v);
        }
        assert_eq!(bin_to_bcd(59), 0x59);
    }
}
