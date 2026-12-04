//! `INT 13h` Disk Services backed by `crabefi-drivers::drivers::storage`
//! (NVMe, AHCI, SDHCI, USB Mass Storage, and platform block devices).
//!
//! Only devices with 512-byte sectors become BIOS drives (`0x80..`); legacy
//! real-mode software assumes that sector size everywhere.

use crabefi_drivers::drivers::storage::{self, StorageId};
use heapless::Vec;
use spin::Mutex;
use zerocopy::little_endian::{U16, U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use crate::bios::e820;
use crate::bregs::Bregs;

const DISK_RET_SUCCESS: u8 = 0x00;
const DISK_RET_EPARAM: u8 = 0x01;
const DISK_RET_ESECTOR: u8 = 0x04;
const DISK_RET_ECONTROLLER: u8 = 0x20;
const MAX_BIOS_DRIVES: usize = 32;
const SECTOR: usize = 512;
const BOUNCE_SECTORS: usize = 128; // 64 KiB static bounce buffer (no heap use in INT 13h)

/// CHS translation used for `AH=02h/03h/04h/08h`.
const HEADS: u64 = 255;
const SECTORS_PER_TRACK: u64 = 63;

/// BIOS Disk Address Packet (DAP) passed at `DS:SI` (`AH=42h/43h/44h/47h`).
#[repr(C)]
#[derive(Debug, Clone, Copy, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
struct DiskAddressPacket {
    size: u8,
    reserved: u8,
    count: U16,
    buf_off: U16,
    buf_seg: U16,
    lba: U64,
}

/// EDD 1.1 drive parameters returned by `AH=48h` at `DS:SI`.
#[repr(C)]
#[derive(Debug, Clone, Copy, IntoBytes, Immutable, KnownLayout, Unaligned)]
struct EddDriveParams {
    size: U16,
    flags: U16,
    cylinders: U32,
    heads: U32,
    sectors_per_track: U32,
    total_sectors: U64,
    bytes_per_sector: U16,
}

#[derive(Clone, Copy)]
struct DriveEntry {
    id: StorageId,
    total_sectors: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dir {
    Read,
    Write,
}

static DRIVES: Mutex<Vec<DriveEntry, MAX_BIOS_DRIVES>> = Mutex::new(Vec::new());
static LAST_STATUS: Mutex<u8> = Mutex::new(DISK_RET_SUCCESS);
static BOUNCE: Mutex<[u8; BOUNCE_SECTORS * SECTOR]> = Mutex::new([0; BOUNCE_SECTORS * SECTOR]);

/// Snapshot discovered `crabefi-drivers` storage devices as BIOS drives `0x80..`.
pub fn init_drives() -> u8 {
    let mut table = DRIVES.lock();
    table.clear();
    for dev in storage::devices() {
        let Ok((total_sectors, sector_size)) = storage::with_disk(dev.id, |disk| {
            let info = disk.info();
            (info.num_blocks, info.block_size)
        }) else {
            continue;
        };
        if sector_size as usize != SECTOR {
            log::warn!(
                "{}: {}-byte sectors; not exposed via INT 13h",
                dev.id.description(),
                sector_size
            );
            continue;
        }
        if table.is_full() {
            log::warn!("{}: too many disks; not exposed", dev.id.description());
            continue;
        }
        let bios_num = 0x80 + table.len() as u8;
        log::info!(
            "INT 13h drive {:#04x}: {} ({} sectors)",
            bios_num,
            dev.id.description(),
            total_sectors
        );
        let _ = table.push(DriveEntry {
            id: dev.id,
            total_sectors,
        });
    }
    table.len() as u8
}

/// Number of registered BIOS hard drives (`0x80..`).
pub fn drive_count() -> u8 {
    DRIVES.lock().len() as u8
}

fn drive(dl: u8) -> Option<DriveEntry> {
    let idx = dl.checked_sub(0x80)?;
    DRIVES.lock().get(idx as usize).copied()
}

/// Transfer `count` sectors at `lba` between drive `dl` and physical memory
/// at `buf`. On failure returns the status and the number of sectors done.
fn transfer(dir: Dir, dl: u8, lba: u64, count: u16, buf: u64) -> Result<(), (u8, u16)> {
    let entry = drive(dl).ok_or((DISK_RET_EPARAM, 0))?;
    if lba
        .checked_add(count as u64)
        .is_none_or(|end| end > entry.total_sectors)
    {
        return Err((DISK_RET_ESECTOR, 0));
    }
    if count == 0 {
        return Ok(());
    }
    let bytes_total = count as u64 * SECTOR as u64;
    // Reject buffers that don't fit in the current CPU's address space
    // (e.g. a 64-bit DAP address >= 4 GiB in the 32-bit build).
    if !crate::phys_range_fits(buf, bytes_total) {
        return Err((DISK_RET_EPARAM, 0));
    }
    if buf
        .checked_add(bytes_total)
        .is_none_or(|end| e820::overlaps_crabios(buf, end))
    {
        return Err((DISK_RET_EPARAM, 0));
    }

    let mut bounce = BOUNCE.lock();
    let mut done = 0u16;
    while done < count {
        let chunk = ((count - done) as usize).min(BOUNCE_SECTORS);
        let bytes = chunk * SECTOR;
        let cur_lba = lba + done as u64;
        let cur_buf = buf + done as u64 * SECTOR as u64;
        let Some(slice) = bounce.get_mut(..bytes) else {
            return Err((DISK_RET_EPARAM, done));
        };
        if dir == Dir::Write {
            // SAFETY: `cur_buf` is the caller's buffer in identity-mapped RAM,
            // checked above not to overlap crabios memory.
            unsafe {
                core::ptr::copy_nonoverlapping(cur_buf as *const u8, slice.as_mut_ptr(), bytes);
            }
        }
        let ok = storage::with_disk(entry.id, |disk| match dir {
            Dir::Read => disk.read_blocks(cur_lba, chunk as u32, slice),
            Dir::Write => disk.write_blocks(cur_lba, chunk as u32, slice),
        })
        .is_ok_and(|res| res.is_ok());
        if !ok {
            return Err((DISK_RET_ECONTROLLER, done));
        }
        if dir == Dir::Read {
            // SAFETY: as above.
            unsafe {
                core::ptr::copy_nonoverlapping(slice.as_ptr(), cur_buf as *mut u8, bytes);
            }
        }
        done += chunk as u16;
    }
    Ok(())
}

/// Read `count` sectors from BIOS drive `dl` at `lba` into `dest_phys`.
pub fn read_lba(dl: u8, lba: u64, count: u16, dest_phys: u64) -> Result<(), u8> {
    transfer(Dir::Read, dl, lba, count, dest_phys).map_err(|(status, _)| status)
}

fn finish(regs: &mut Bregs, status: u8) {
    *LAST_STATUS.lock() = status;
    regs.set_ah(status);
    if status == DISK_RET_SUCCESS {
        regs.clear_cf();
    } else {
        regs.set_cf();
    }
}

/// Decode the CHS address in CX/DH into an LBA.
fn chs_lba(regs: &Bregs) -> Option<u64> {
    let sector = (regs.cl() & 0x3F) as u64;
    let cylinder = (((regs.cl() & 0xC0) as u64) << 2) | regs.ch() as u64;
    let head = regs.dh() as u64;
    if sector == 0 || sector > SECTORS_PER_TRACK || head >= HEADS {
        return None;
    }
    Some((cylinder * HEADS + head) * SECTORS_PER_TRACK + (sector - 1))
}

fn read_dap(regs: &Bregs) -> Option<(u64, DiskAddressPacket)> {
    let addr = Bregs::far_to_phys(regs.ds, regs.si());
    // SAFETY: the caller passed a DAP at DS:SI.
    let bytes = unsafe { core::slice::from_raw_parts(addr as *const u8, 16) };
    let (dap, _) = DiskAddressPacket::read_from_prefix(bytes).ok()?;
    (dap.size >= 16).then_some((addr, dap))
}

/// Buffer of a DAP: `seg:off`, or the 64-bit flat address at offset 0x10
/// when `seg:off` is `FFFF:FFFF` and the packet is at least 0x18 bytes.
fn dap_buffer(addr: u64, dap: &DiskAddressPacket) -> u64 {
    if dap.size >= 0x18 && dap.buf_seg.get() == 0xFFFF && dap.buf_off.get() == 0xFFFF {
        // SAFETY: the caller declared a DAP of at least 0x18 bytes.
        unsafe { core::ptr::read_unaligned((addr + 0x10) as *const u64) }
    } else {
        Bregs::far_to_phys(dap.buf_seg.get(), dap.buf_off.get())
    }
}

fn set_dap_count(addr: u64, count: u16) {
    // SAFETY: `addr + 2` is the DAP sector count the caller passed.
    unsafe { core::ptr::write_unaligned((addr + 2) as *mut u16, count) };
}

pub fn handle(regs: &mut Bregs) {
    let dl = regs.dl();
    match regs.ah() {
        // AH=00h reset, 0Dh alternate reset, 10h test ready, 11h recalibrate.
        0x00 | 0x0D | 0x10 | 0x11 => {
            let status = if drive(dl).is_some() {
                DISK_RET_SUCCESS
            } else {
                DISK_RET_EPARAM
            };
            finish(regs, status);
        }
        // AH=01h: Status of last operation.
        0x01 => {
            let st = *LAST_STATUS.lock();
            regs.set_al(st);
            finish(regs, DISK_RET_SUCCESS);
        }
        // AH=02h/03h: CHS read/write AL sectors to/from ES:BX.
        0x02 | 0x03 => {
            let dir = if regs.ah() == 0x02 {
                Dir::Read
            } else {
                Dir::Write
            };
            let Some(lba) = chs_lba(regs) else {
                return finish(regs, DISK_RET_EPARAM);
            };
            let buf = Bregs::far_to_phys(regs.es, regs.bx());
            match transfer(dir, dl, lba, regs.al() as u16, buf) {
                Ok(()) => finish(regs, DISK_RET_SUCCESS),
                Err((status, done)) => {
                    regs.set_al(done as u8);
                    finish(regs, status);
                }
            }
        }
        // AH=04h: Verify sectors (CHS) — checks the address range.
        // AH=0Ch: Seek (CHS).
        0x04 | 0x0C => {
            let count = if regs.ah() == 0x04 {
                regs.al() as u64
            } else {
                1
            };
            let ok = chs_lba(regs).zip(drive(dl)).is_some_and(|(lba, d)| {
                lba.checked_add(count)
                    .is_some_and(|end| end <= d.total_sectors)
            });
            finish(
                regs,
                if ok {
                    DISK_RET_SUCCESS
                } else {
                    DISK_RET_ESECTOR
                },
            );
        }
        // AH=08h: Drive parameters (CHS geometry).
        0x08 => {
            let Some(d) = drive(dl) else {
                return finish(regs, DISK_RET_EPARAM);
            };
            let cyls = (d.total_sectors / (HEADS * SECTORS_PER_TRACK)).clamp(1, 1024) as u16;
            let max_cyl = cyls - 1;
            regs.set_al(0);
            regs.set_bl(0);
            regs.set_dh((HEADS - 1) as u8);
            regs.set_dl(drive_count());
            regs.set_cx(((max_cyl & 0xFF) << 8) | (((max_cyl >> 8) & 0x03) << 6) | 63);
            finish(regs, DISK_RET_SUCCESS);
        }
        // AH=15h: Disk type — fixed disk, CX:DX = sector count.
        0x15 => {
            let Some(d) = drive(dl) else {
                return finish(regs, DISK_RET_EPARAM);
            };
            let sectors = d.total_sectors.min(u32::MAX as u64) as u32;
            regs.set_cx((sectors >> 16) as u16);
            regs.set_dx(sectors as u16);
            *LAST_STATUS.lock() = DISK_RET_SUCCESS;
            regs.set_ah(0x03);
            regs.clear_cf();
        }
        // AH=41h: EDD installation check. Version 1.1 with the fixed-disk
        // access subset (AH=42h, 43h, 44h, 47h, 48h), all implemented below.
        0x41 => {
            if regs.bx() != 0x55AA || drive(dl).is_none() {
                return finish(regs, DISK_RET_EPARAM);
            }
            regs.set_bx(0xAA55);
            regs.set_cx(0x0001);
            *LAST_STATUS.lock() = DISK_RET_SUCCESS;
            regs.set_ah(0x21);
            regs.clear_cf();
        }
        // AH=42h/43h: Extended read/write. The DAP count is updated with the
        // number of sectors transferred.
        0x42 | 0x43 => {
            let dir = if regs.ah() == 0x42 {
                Dir::Read
            } else {
                Dir::Write
            };
            let Some((addr, dap)) = read_dap(regs) else {
                return finish(regs, DISK_RET_EPARAM);
            };
            let buf = dap_buffer(addr, &dap);
            match transfer(dir, dl, dap.lba.get(), dap.count.get(), buf) {
                Ok(()) => finish(regs, DISK_RET_SUCCESS),
                Err((status, done)) => {
                    set_dap_count(addr, done);
                    finish(regs, status);
                }
            }
        }
        // AH=44h: Extended verify; AH=47h: Extended seek.
        0x44 | 0x47 => {
            let Some((_, dap)) = read_dap(regs) else {
                return finish(regs, DISK_RET_EPARAM);
            };
            let count = if regs.ah() == 0x44 {
                dap.count.get() as u64
            } else {
                1
            };
            let ok = drive(dl).is_some_and(|d| {
                dap.lba
                    .get()
                    .checked_add(count)
                    .is_some_and(|end| end <= d.total_sectors)
            });
            finish(
                regs,
                if ok {
                    DISK_RET_SUCCESS
                } else {
                    DISK_RET_ESECTOR
                },
            );
        }
        // AH=48h: Extended drive parameters into the caller's buffer at DS:SI,
        // whose first word is the buffer size (at least 26 bytes).
        0x48 => {
            let Some(d) = drive(dl) else {
                return finish(regs, DISK_RET_EPARAM);
            };
            let dst = Bregs::far_to_phys(regs.ds, regs.si());
            // SAFETY: the caller's result buffer starts with its size.
            let buf_size = unsafe { core::ptr::read_unaligned(dst as *const u16) };
            let params = EddDriveParams {
                size: U16::new(core::mem::size_of::<EddDriveParams>() as u16),
                flags: U16::new(0x0002), // CHS information valid
                cylinders: U32::new(
                    (d.total_sectors / (HEADS * SECTORS_PER_TRACK)).min(u32::MAX as u64) as u32,
                ),
                heads: U32::new(HEADS as u32),
                sectors_per_track: U32::new(SECTORS_PER_TRACK as u32),
                total_sectors: U64::new(d.total_sectors),
                bytes_per_sector: U16::new(SECTOR as u16),
            };
            let bytes = params.as_bytes();
            if (buf_size as usize) < bytes.len() {
                return finish(regs, DISK_RET_EPARAM);
            }
            // SAFETY: the caller declared a buffer of at least `bytes.len()` bytes.
            unsafe {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst as *mut u8, bytes.len());
            }
            finish(regs, DISK_RET_SUCCESS);
        }
        other => {
            log::debug!("INT 13h unhandled AH={:#04x} DL={:#04x}", other, dl);
            finish(regs, DISK_RET_EPARAM);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chs(cyl: u16, head: u8, sector: u8) -> Bregs {
        let mut r = Bregs::default();
        r.set_ch(cyl as u8);
        r.set_cl(((cyl >> 2) as u8 & 0xC0) | sector);
        r.set_dh(head);
        r
    }

    #[test]
    fn chs_translation() {
        assert_eq!(chs_lba(&chs(0, 0, 1)), Some(0));
        assert_eq!(chs_lba(&chs(0, 1, 1)), Some(63));
        assert_eq!(chs_lba(&chs(1, 0, 1)), Some(255 * 63));
        assert_eq!(chs_lba(&chs(1023, 254, 63)), Some(1024 * 255 * 63 - 1));
        assert_eq!(chs_lba(&chs(0, 0, 0)), None);
        assert_eq!(chs_lba(&chs(0, 255, 1)), None);
    }

    #[test]
    fn edd_params_layout() {
        assert_eq!(core::mem::size_of::<EddDriveParams>(), 26);
        assert_eq!(core::mem::size_of::<DiskAddressPacket>(), 16);
    }
}
