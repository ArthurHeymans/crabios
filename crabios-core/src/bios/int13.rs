//! `INT 13h` Disk Services backed by `crabefi-drivers::drivers::storage`
//! (NVMe, AHCI, SDHCI, USB Mass Storage, and platform block devices).

use crabefi_drivers::drivers::storage::{self, StorageId};
use heapless::Vec;
use spin::Mutex;
use zerocopy::little_endian::{U16, U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use crate::bregs::Bregs;

const DISK_RET_SUCCESS: u8 = 0x00;
const DISK_RET_EPARAM: u8 = 0x01;
const DISK_RET_ECONTROLLER: u8 = 0x20;
const MAX_BIOS_DRIVES: usize = 32;
const BOUNCE_SECTORS: usize = 128; // 64 KiB static bounce buffer (zero heap alloc on INT 13h)

/// BIOS Disk Address Packet (DAP) passed by `INT 13h AH=42h` at `DS:SI`.
#[repr(C)]
#[derive(Debug, Clone, Copy, FromBytes, Immutable, KnownLayout, Unaligned)]
struct DiskAddressPacket {
    size: u8,
    reserved: u8,
    count: U16,
    buf_off: U16,
    buf_seg: U16,
    lba: U64,
}

/// EDD Drive Parameters returned by `INT 13h AH=48h` at `DS:SI`.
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

struct DriveEntry {
    id: StorageId,
    total_sectors: u64,
    sector_size: u32,
}

static DRIVES: Mutex<Vec<DriveEntry, MAX_BIOS_DRIVES>> = Mutex::new(Vec::new());
static LAST_STATUS: Mutex<u8> = Mutex::new(DISK_RET_SUCCESS);
static BOUNCE: Mutex<[u8; BOUNCE_SECTORS * 512]> = Mutex::new([0; BOUNCE_SECTORS * 512]);

/// Snapshot all discovered `crabefi-drivers` storage devices as BIOS drives `0x80..`.
pub fn init_drives() -> u8 {
    let devices = storage::devices();
    let mut table = DRIVES.lock();
    table.clear();
    for dev in devices {
        if table.is_full() {
            break;
        }
        let Ok((total_sectors, sector_size)) = storage::with_disk(dev.id, |disk| {
            let info = disk.info();
            (info.num_blocks, info.block_size)
        }) else {
            continue;
        };
        let bios_num = 0x80u8.saturating_add(table.len() as u8);
        log::info!(
            "INT 13h drive {:#04x}: {} ({} sectors x {} bytes)",
            bios_num,
            dev.id.description(),
            total_sectors,
            sector_size
        );
        let _ = table.push(DriveEntry {
            id: dev.id,
            total_sectors,
            sector_size,
        });
    }
    table.len().min(u8::MAX as usize) as u8
}

/// Number of registered BIOS hard drives (`0x80..`).
pub fn drive_count() -> u8 {
    DRIVES.lock().len().min(u8::MAX as usize) as u8
}

/// Read `count` 512-byte sectors from BIOS drive `dl` starting at `lba` into `dest_phys`.
pub fn read_lba(dl: u8, lba: u64, count: u16, dest_phys: u64) -> Result<(), u8> {
    if dl < 0x80 {
        return Err(DISK_RET_EPARAM);
    }
    let idx = (dl - 0x80) as usize;
    let (id, sector_size) = {
        let table = DRIVES.lock();
        let entry = table.get(idx).ok_or(DISK_RET_EPARAM)?;
        (entry.id, entry.sector_size as usize)
    };
    if count == 0 {
        return Ok(());
    }
    if sector_size != 512 {
        return Err(DISK_RET_EPARAM);
    }

    let mut bounce = BOUNCE.lock();
    let mut remaining = count as usize;
    let mut cur_lba = lba;
    let mut cur_dest = dest_phys;

    while remaining > 0 {
        let chunk = remaining.min(BOUNCE_SECTORS);
        let bytes = chunk * 512;
        let Some(slice) = bounce.get_mut(..bytes) else {
            return Err(DISK_RET_EPARAM);
        };
        let ok = storage::with_disk(id, |disk| disk.read_blocks(cur_lba, chunk as u32, slice))
            .ok()
            .and_then(|res| res.ok())
            .is_some();
        if !ok {
            return Err(DISK_RET_ECONTROLLER);
        }
        // SAFETY: `cur_dest` is the real-mode caller's buffer in identity-mapped RAM.
        unsafe {
            core::ptr::copy_nonoverlapping(slice.as_ptr(), cur_dest as *mut u8, bytes);
        }
        remaining -= chunk;
        cur_lba = cur_lba.saturating_add(chunk as u64);
        cur_dest = cur_dest.saturating_add(bytes as u64);
    }
    Ok(())
}

/// Write `count` 512-byte sectors to BIOS drive `dl` starting at `lba` from `src_phys`.
pub fn write_lba(dl: u8, lba: u64, count: u16, src_phys: u64) -> Result<(), u8> {
    if dl < 0x80 {
        return Err(DISK_RET_EPARAM);
    }
    let idx = (dl - 0x80) as usize;
    let (id, sector_size) = {
        let table = DRIVES.lock();
        let entry = table.get(idx).ok_or(DISK_RET_EPARAM)?;
        (entry.id, entry.sector_size as usize)
    };
    if count == 0 {
        return Ok(());
    }
    if sector_size != 512 {
        return Err(DISK_RET_EPARAM);
    }

    let mut bounce = BOUNCE.lock();
    let mut remaining = count as usize;
    let mut cur_lba = lba;
    let mut cur_src = src_phys;

    while remaining > 0 {
        let chunk = remaining.min(BOUNCE_SECTORS);
        let bytes = chunk * 512;
        let Some(slice) = bounce.get_mut(..bytes) else {
            return Err(DISK_RET_EPARAM);
        };
        // SAFETY: `cur_src` is the real-mode caller's buffer in identity-mapped RAM.
        unsafe {
            core::ptr::copy_nonoverlapping(cur_src as *const u8, slice.as_mut_ptr(), bytes);
        }
        let ok = storage::with_disk(id, |disk| disk.write_blocks(cur_lba, chunk as u32, slice))
            .ok()
            .and_then(|res| res.ok())
            .is_some();
        if !ok {
            return Err(DISK_RET_ECONTROLLER);
        }
        remaining -= chunk;
        cur_lba = cur_lba.saturating_add(chunk as u64);
        cur_src = cur_src.saturating_add(bytes as u64);
    }
    Ok(())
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

pub fn handle(regs: &mut Bregs) {
    let dl = regs.dl();
    match regs.ah() {
        // AH=00h: Reset disk system
        0x00 => finish(regs, DISK_RET_SUCCESS),
        // AH=01h: Get status of last operation
        0x01 => {
            let st = *LAST_STATUS.lock();
            finish(regs, st);
        }
        // AH=02h: CHS Read Sectors
        0x02 => {
            let count = regs.al() as u16;
            let sector = (regs.cl() & 0x3F) as u64;
            let cylinder = (((regs.cl() & 0xC0) as u64) << 2) | (regs.ch() as u64);
            let head = regs.dh() as u64;
            if sector == 0 {
                finish(regs, DISK_RET_EPARAM);
                return;
            }
            // Standard LBA-translated CHS geometry: 255 heads, 63 sectors/track.
            let lba = (cylinder * 255 + head) * 63 + (sector - 1);
            let dest_phys = Bregs::far_to_phys(regs.es, regs.bx());
            match read_lba(dl, lba, count, dest_phys) {
                Ok(()) => finish(regs, DISK_RET_SUCCESS),
                Err(e) => finish(regs, e),
            }
        }
        // AH=03h: CHS Write Sectors
        0x03 => {
            let count = regs.al() as u16;
            let sector = (regs.cl() & 0x3F) as u64;
            let cylinder = (((regs.cl() & 0xC0) as u64) << 2) | (regs.ch() as u64);
            let head = regs.dh() as u64;
            if sector == 0 {
                finish(regs, DISK_RET_EPARAM);
                return;
            }
            let lba = (cylinder * 255 + head) * 63 + (sector - 1);
            let src_phys = Bregs::far_to_phys(regs.es, regs.bx());
            match write_lba(dl, lba, count, src_phys) {
                Ok(()) => finish(regs, DISK_RET_SUCCESS),
                Err(e) => finish(regs, e),
            }
        }
        // AH=08h: Get drive parameters
        0x08 => {
            let Some((count, total_sectors)) = dl.checked_sub(0x80).and_then(|idx| {
                let table = DRIVES.lock();
                let entry = table.get(idx as usize)?;
                Some((table.len().min(u8::MAX as usize) as u8, entry.total_sectors))
            }) else {
                finish(regs, DISK_RET_EPARAM);
                return;
            };
            let cyls = (total_sectors / (255 * 63)).clamp(1, 1024) as u16;
            let max_cyl = cyls.saturating_sub(1);
            regs.set_ax(0);
            regs.set_dh(254); // max head (255 heads)
            regs.set_dl(count);
            regs.set_cx(((max_cyl & 0xFF) << 8) | (((max_cyl >> 8) & 0x03) << 6) | 63);
            finish(regs, DISK_RET_SUCCESS);
        }
        // AH=41h: Check EDD extensions present
        0x41 => {
            if regs.bx() != 0x55AA || dl < 0x80 || (dl - 0x80) >= drive_count() {
                finish(regs, DISK_RET_EPARAM);
                return;
            }
            regs.set_bx(0xAA55);
            regs.set_cx(0x0001); // Fixed disk access subset (AH=42h-44h, 47h, 48h)
            regs.set_ah(0x30); // EDD 3.0
            regs.clear_cf();
        }
        // AH=42h: Extended Read Sectors (LBA)
        0x42 => {
            let dap_phys = Bregs::far_to_phys(regs.ds, regs.si());
            // SAFETY: Caller passed a valid 16-byte DAP at DS:SI.
            let dap_bytes = unsafe {
                core::slice::from_raw_parts(
                    dap_phys as *const u8,
                    core::mem::size_of::<DiskAddressPacket>(),
                )
            };
            let Ok((dap, _)) = DiskAddressPacket::read_from_prefix(dap_bytes) else {
                finish(regs, DISK_RET_EPARAM);
                return;
            };
            if dap.size < 16 {
                finish(regs, DISK_RET_EPARAM);
                return;
            }
            let dest_phys = Bregs::far_to_phys(dap.buf_seg.get(), dap.buf_off.get());
            match read_lba(dl, dap.lba.get(), dap.count.get(), dest_phys) {
                Ok(()) => finish(regs, DISK_RET_SUCCESS),
                Err(e) => finish(regs, e),
            }
        }
        // AH=43h: Extended Write Sectors (LBA)
        0x43 => {
            let dap_phys = Bregs::far_to_phys(regs.ds, regs.si());
            // SAFETY: Caller passed a valid 16-byte DAP at DS:SI.
            let dap_bytes = unsafe {
                core::slice::from_raw_parts(
                    dap_phys as *const u8,
                    core::mem::size_of::<DiskAddressPacket>(),
                )
            };
            let Ok((dap, _)) = DiskAddressPacket::read_from_prefix(dap_bytes) else {
                finish(regs, DISK_RET_EPARAM);
                return;
            };
            if dap.size < 16 {
                finish(regs, DISK_RET_EPARAM);
                return;
            }
            let src_phys = Bregs::far_to_phys(dap.buf_seg.get(), dap.buf_off.get());
            match write_lba(dl, dap.lba.get(), dap.count.get(), src_phys) {
                Ok(()) => finish(regs, DISK_RET_SUCCESS),
                Err(e) => finish(regs, e),
            }
        }
        // AH=48h: Extended Get Drive Parameters
        0x48 => {
            let Some((total_sectors, sector_size)) = dl.checked_sub(0x80).and_then(|idx| {
                let table = DRIVES.lock();
                let e = table.get(idx as usize)?;
                Some((e.total_sectors, e.sector_size as u16))
            }) else {
                finish(regs, DISK_RET_EPARAM);
                return;
            };
            let params = EddDriveParams {
                size: U16::new(core::mem::size_of::<EddDriveParams>() as u16),
                flags: U16::new(0x0002), // Geometry valid
                cylinders: U32::new((total_sectors / (255 * 63)).min(u32::MAX as u64) as u32),
                heads: U32::new(255),
                sectors_per_track: U32::new(63),
                total_sectors: U64::new(total_sectors),
                bytes_per_sector: U16::new(sector_size),
            };
            let dst_phys = Bregs::far_to_phys(regs.ds, regs.si());
            let bytes = params.as_bytes();
            // SAFETY: Caller passed buffer at DS:SI of at least 26 bytes.
            unsafe {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst_phys as *mut u8, bytes.len());
            }
            finish(regs, DISK_RET_SUCCESS);
        }
        _ => {
            log::debug!("INT 13h unhandled AH={:#04x} DL={:#04x}", regs.ah(), dl);
            finish(regs, DISK_RET_EPARAM);
        }
    }
}
