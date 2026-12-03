//! Minimal `zerocopy` coreboot table parser: memory map, framebuffer, serial
//! console, ACPI RSDP, CBMEM entries (SMBIOS), and the forward tag.

use crabefi_drivers::drivers::serial::SerialConfig;
use crabefi_drivers::platform::PciEcamRegion;
use crabefi_memmap::{MemoryRegion, RegionType};
use crabefi_ui::FramebufferConfig;
use heapless::Vec;
use zerocopy::little_endian::{U32, U64};
use zerocopy::{FromBytes, Immutable, KnownLayout, Unaligned};

const LB_HEADER_SIGNATURE: [u8; 4] = *b"LBIO";
const LB_TAG_MEMORY: u32 = 0x0001;
const LB_TAG_SERIAL: u32 = 0x000F;
const LB_TAG_FORWARD: u32 = 0x0011;
const LB_TAG_FRAMEBUFFER: u32 = 0x0012;
const LB_TAG_CBMEM_ENTRY: u32 = 0x0031;
const LB_TAG_ACPI_RSDP: u32 = 0x0043;

const LB_SERIAL_TYPE_MEMORY_MAPPED: u32 = 2;
const CBMEM_ID_ACPI: u32 = 0x4143_5049;
const CBMEM_ID_SMBIOS: u32 = 0x534D_4254;

const LB_MEM_RAM: u32 = 1;
const LB_MEM_ACPI: u32 = 3;
const LB_MEM_NVS: u32 = 4;

#[repr(C)]
#[derive(FromBytes, Immutable, KnownLayout, Unaligned)]
struct LbHeader {
    signature: [u8; 4],
    header_bytes: U32,
    header_checksum: U32,
    table_bytes: U32,
    table_checksum: U32,
    table_entries: U32,
}

#[repr(C)]
#[derive(FromBytes, Immutable, KnownLayout, Unaligned)]
struct LbRecord {
    tag: U32,
    size: U32,
}

#[repr(C)]
#[derive(FromBytes, Immutable, KnownLayout, Unaligned)]
struct LbForward {
    tag: U32,
    size: U32,
    forward: U64,
}

#[repr(C)]
#[derive(FromBytes, Immutable, KnownLayout, Unaligned)]
struct LbSerial {
    tag: U32,
    size: U32,
    kind: U32,
    baseaddr: U32,
    baud: U32,
    regwidth: U32,
    input_hertz: U32,
}

#[repr(C)]
#[derive(FromBytes, Immutable, KnownLayout, Unaligned)]
struct LbCbmemEntry {
    tag: U32,
    size: U32,
    address: U64,
    entry_size: U32,
    id: U32,
}

#[repr(C)]
#[derive(FromBytes, Immutable, KnownLayout, Unaligned)]
struct LbMemoryRange {
    start: U64,
    size: U64,
    kind: U32,
}

#[repr(C)]
#[derive(FromBytes, Immutable, KnownLayout, Unaligned)]
struct LbFramebuffer {
    tag: U32,
    size: U32,
    physical_address: U64,
    x_resolution: U32,
    y_resolution: U32,
    bytes_per_line: U32,
    bits_per_pixel: u8,
    red_mask_pos: u8,
    red_mask_size: u8,
    green_mask_pos: u8,
    green_mask_size: u8,
    blue_mask_pos: u8,
    blue_mask_size: u8,
    reserved_mask_pos: u8,
    reserved_mask_size: u8,
}

#[derive(Default)]
pub struct CorebootTables {
    pub memory_map: Vec<MemoryRegion, 64>,
    pub framebuffer: Option<FramebufferConfig>,
    pub serial: Option<SerialConfig>,
    pub acpi_rsdp: Option<u64>,
    pub smbios_entry: Option<u64>,
    /// CBMEM `ACPI` area, used to find the RSDP on coreboot builds without
    /// `LB_TAG_ACPI_RSDP`.
    acpi_area: Option<(u64, u32)>,
}

/// Read a `T` at physical address `addr`.
fn read_at<T: FromBytes + KnownLayout + Immutable>(addr: u64) -> Option<T> {
    // SAFETY: coreboot tables and the ACPI tables they reference are in
    // identity-mapped memory.
    let bytes =
        unsafe { core::slice::from_raw_parts(addr as *const u8, core::mem::size_of::<T>()) };
    T::read_from_bytes(bytes).ok()
}

/// Find the RSDP at the start of coreboot's CBMEM `ACPI` area.
fn rsdp_in_area(base: u64, size: u32) -> Option<u64> {
    (base..base + (size as u64).min(0x1000))
        .step_by(16)
        .find(|&a| read_at::<[u8; 8]>(a).is_some_and(|sig| &sig == b"RSD PTR "))
}

/// PCIe ECAM regions from the ACPI MCFG table.
pub fn mcfg_regions(rsdp: u64) -> Vec<PciEcamRegion, 4> {
    let mut out = Vec::new();
    let Some(rsdp_bytes) = read_at::<[u8; 36]>(rsdp) else {
        return out;
    };
    if &rsdp_bytes[..8] != b"RSD PTR " {
        return out;
    }
    let rev = rsdp_bytes[15];
    let xsdt = u64::from_le_bytes(rsdp_bytes[24..32].try_into().unwrap_or_default());
    let (sdt, entry_size) = if rev >= 2 && xsdt != 0 {
        (xsdt, 8)
    } else {
        (
            u32::from_le_bytes(rsdp_bytes[16..20].try_into().unwrap_or_default()) as u64,
            4,
        )
    };
    if sdt == 0 {
        return out;
    }
    let Some(len) = read_at::<[u8; 8]>(sdt).map(|h| u32::from_le_bytes([h[4], h[5], h[6], h[7]]))
    else {
        return out;
    };
    for ptr in (sdt + 36..sdt + len as u64).step_by(entry_size) {
        let table = if entry_size == 8 {
            read_at::<U64>(ptr).map(|v| v.get())
        } else {
            read_at::<U32>(ptr).map(|v| v.get() as u64)
        };
        let Some(table) = table else { continue };
        let Some(hdr) = read_at::<[u8; 8]>(table) else {
            continue;
        };
        if &hdr[..4] != b"MCFG" {
            continue;
        }
        let mcfg_len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64;
        for entry in (table + 44..table + mcfg_len).step_by(16) {
            let Some(e) = read_at::<[u8; 16]>(entry) else {
                break;
            };
            let region = PciEcamRegion {
                base: u64::from_le_bytes(e[0..8].try_into().unwrap_or_default()),
                segment: u16::from_le_bytes([e[8], e[9]]),
                bus_start: e[10],
                bus_end: e[11],
            };
            if region.is_valid() {
                let _ = out.push(region);
            }
        }
    }
    out
}

/// Locate the coreboot table header (checking `hint`, then `0x0000..0x1000` and `0xF0000..0x100000`).
fn find_header(hint: u64) -> Option<u64> {
    let check = |addr: u64| -> bool {
        if addr == 0 {
            return false;
        }
        // SAFETY: Scanning known coreboot table locations in identity-mapped RAM.
        let bytes = unsafe {
            core::slice::from_raw_parts(addr as *const u8, core::mem::size_of::<LbHeader>())
        };
        let Ok((hdr, _)) = LbHeader::read_from_prefix(bytes) else {
            return false;
        };
        hdr.signature == LB_HEADER_SIGNATURE
            && hdr.header_bytes.get() >= 24
            && hdr.table_bytes.get() > 0
    };

    if check(hint) {
        return Some(hint);
    }
    for base in [0x0000_0000u64, 0x000F_0000u64] {
        for off in (0..0x1000u64).step_by(16) {
            if check(base + off) {
                return Some(base + off);
            }
        }
    }
    None
}

/// Parse coreboot's memory map and optional linear framebuffer record.
pub fn parse_tables(hint: u64) -> CorebootTables {
    let mut out = CorebootTables::default();
    let Some(mut hdr_addr) = find_header(hint) else {
        return out;
    };

    // Follow at most 4 forwarding records.
    for _ in 0..4 {
        // SAFETY: `hdr_addr` validated by `find_header`.
        let hdr_bytes = unsafe {
            core::slice::from_raw_parts(hdr_addr as *const u8, core::mem::size_of::<LbHeader>())
        };
        let Ok((hdr, _)) = LbHeader::read_from_prefix(hdr_bytes) else {
            break;
        };

        let table_start = hdr_addr + hdr.header_bytes.get() as u64;
        let table_end = table_start + hdr.table_bytes.get() as u64;
        let mut cursor = table_start;
        let mut forwarded = None;

        while cursor + 8 <= table_end {
            let rec_bytes = unsafe { core::slice::from_raw_parts(cursor as *const u8, 8) };
            let Ok((rec, _)) = LbRecord::read_from_prefix(rec_bytes) else {
                break;
            };
            let rec_size = rec.size.get();
            if rec_size < 8 || cursor + rec_size as u64 > table_end {
                break;
            }

            match rec.tag.get() {
                LB_TAG_FORWARD if rec_size >= 16 => {
                    let fwd_bytes = unsafe { core::slice::from_raw_parts(cursor as *const u8, 16) };
                    if let Ok((fwd, _)) = LbForward::read_from_prefix(fwd_bytes) {
                        forwarded = Some(fwd.forward.get());
                    }
                }
                LB_TAG_MEMORY => {
                    let mut entry_off = 8usize;
                    let entry_size = core::mem::size_of::<LbMemoryRange>();
                    while entry_off + entry_size <= rec_size as usize {
                        let e_bytes = unsafe {
                            core::slice::from_raw_parts(
                                (cursor + entry_off as u64) as *const u8,
                                entry_size,
                            )
                        };
                        if let Ok((range, _)) = LbMemoryRange::read_from_prefix(e_bytes) {
                            let region_type = match range.kind.get() {
                                LB_MEM_RAM => RegionType::Ram,
                                LB_MEM_ACPI => RegionType::AcpiReclaimable,
                                LB_MEM_NVS => RegionType::AcpiNvs,
                                _ => RegionType::Reserved,
                            };
                            let _ = out.memory_map.push(MemoryRegion {
                                base: range.start.get(),
                                size: range.size.get(),
                                region_type,
                            });
                        }
                        entry_off += entry_size;
                    }
                }
                LB_TAG_FRAMEBUFFER
                    if rec_size as usize >= core::mem::size_of::<LbFramebuffer>() =>
                {
                    let fb_bytes = unsafe {
                        core::slice::from_raw_parts(
                            cursor as *const u8,
                            core::mem::size_of::<LbFramebuffer>(),
                        )
                    };
                    if let Ok((fb, _)) = LbFramebuffer::read_from_prefix(fb_bytes) {
                        let bpp_bytes = (fb.bits_per_pixel / 8).max(1) as u32;
                        out.framebuffer = Some(FramebufferConfig {
                            physical_address: fb.physical_address.get(),
                            width: fb.x_resolution.get(),
                            height: fb.y_resolution.get(),
                            stride: fb.bytes_per_line.get() / bpp_bytes,
                            bits_per_pixel: fb.bits_per_pixel,
                            red_mask_pos: fb.red_mask_pos,
                            red_mask_size: fb.red_mask_size,
                            green_mask_pos: fb.green_mask_pos,
                            green_mask_size: fb.green_mask_size,
                            blue_mask_pos: fb.blue_mask_pos,
                            blue_mask_size: fb.blue_mask_size,
                        });
                    }
                }
                LB_TAG_SERIAL if rec_size as usize >= core::mem::size_of::<LbSerial>() => {
                    if let Some(ser) = read_at::<LbSerial>(cursor) {
                        out.serial = Some(SerialConfig {
                            mmio: ser.kind.get() == LB_SERIAL_TYPE_MEMORY_MAPPED,
                            baseaddr: ser.baseaddr.get() as u64,
                            baud: ser.baud.get(),
                            regwidth: ser.regwidth.get(),
                            input_hertz: ser.input_hertz.get(),
                        });
                    }
                }
                LB_TAG_ACPI_RSDP if rec_size >= 16 => {
                    if let Some(fwd) = read_at::<LbForward>(cursor) {
                        out.acpi_rsdp = Some(fwd.forward.get());
                    }
                }
                LB_TAG_CBMEM_ENTRY if rec_size as usize >= core::mem::size_of::<LbCbmemEntry>() => {
                    if let Some(e) = read_at::<LbCbmemEntry>(cursor) {
                        match e.id.get() {
                            CBMEM_ID_SMBIOS => {
                                out.smbios_entry = Some(e.address.get().next_multiple_of(16))
                            }
                            CBMEM_ID_ACPI => {
                                out.acpi_area = Some((e.address.get(), e.entry_size.get()))
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }

            cursor += rec_size as u64;
        }

        if let Some(next) = forwarded {
            hdr_addr = next;
        } else {
            break;
        }
    }

    if out.acpi_rsdp.is_none()
        && let Some((base, size)) = out.acpi_area
    {
        out.acpi_rsdp = rsdp_in_area(base, size);
    }
    out
}
