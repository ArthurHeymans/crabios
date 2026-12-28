//! Minimal `zerocopy` coreboot table parser: memory map, framebuffer, serial
//! console, ACPI RSDP, CBMEM entries (SMBIOS), and the forward tag.

use crabefi_drivers::drivers::serial::{MmioInitPolicy, SerialConfig};
use crabefi_drivers::platform::{EcamReadWidth, MAX_ECAM_REGIONS, PciEcamRegion};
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
pub struct CorebootTables<const N: usize> {
    /// Keep the first excess record so planning rejects an oversized map
    /// after serial registration, even when the UART record comes last.
    pub memory_map: Vec<MemoryRegion, N>,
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
    if addr == 0 || !addressable(addr, core::mem::size_of::<T>() as u64) {
        return None;
    }
    // SAFETY: coreboot tables and the ACPI tables they reference are in
    // identity-mapped memory.
    let bytes =
        unsafe { core::slice::from_raw_parts(addr as *const u8, core::mem::size_of::<T>()) };
    T::read_from_bytes(bytes).ok()
}

fn addressable_under(base: u64, size: u64, max_addr: u64) -> bool {
    size.checked_sub(1)
        .and_then(|last| base.checked_add(last))
        .is_some_and(|last| last <= max_addr)
}

fn addressable(base: u64, size: u64) -> bool {
    addressable_under(base, size, usize::MAX as u64)
}

fn root_sdt(rsdt: u32, xsdt: Option<u64>, max_addr: u64) -> (u64, usize) {
    match xsdt {
        Some(addr) if addr != 0 && addressable_under(addr, 36, max_addr) => (addr, 8),
        _ => (u64::from(rsdt), 4),
    }
}

/// Find the RSDP at the start of coreboot's CBMEM `ACPI` area.
fn rsdp_in_area(base: u64, size: u32) -> Option<u64> {
    (base..base.saturating_add(u64::from(size).min(0x1000)))
        .step_by(16)
        .find(|&a| read_at::<[u8; 8]>(a).is_some_and(|sig| &sig == b"RSD PTR "))
}

/// MCFG gives the base for bus zero. The PCI driver indexes from bus_start.
fn ecam_base(bus_zero: u64, bus_start: u8) -> Option<u64> {
    if bus_zero == 0 {
        return None;
    }
    bus_zero.checked_add(u64::from(bus_start) << 20)
}

fn mcfg_region(e: [u8; 16]) -> Option<PciEcamRegion> {
    let bus_zero = u64::from_le_bytes(e[..8].try_into().ok()?);
    Some(PciEcamRegion {
        base: ecam_base(bus_zero, e[10])?,
        segment: u16::from_le_bytes([e[8], e[9]]),
        bus_start: e[10],
        bus_end: e[11],
        read_width: EcamReadWidth::Native,
    })
}

/// PCIe ECAM regions from the ACPI MCFG table.
///
/// # Safety
/// The RSDP and the tables it refers to must point into readable physical memory.
pub unsafe fn mcfg_regions(rsdp: u64) -> Vec<PciEcamRegion, MAX_ECAM_REGIONS> {
    let mut out = Vec::new();
    let Some(rsdp_bytes) = read_at::<[u8; 36]>(rsdp) else {
        return out;
    };
    if &rsdp_bytes[..8] != b"RSD PTR " {
        return out;
    }
    let rsdt = u32::from_le_bytes(rsdp_bytes[16..20].try_into().unwrap_or_default());
    let xsdt = (rsdp_bytes[15] >= 2)
        .then(|| u64::from_le_bytes(rsdp_bytes[24..32].try_into().unwrap_or_default()));
    let (sdt, entry_size) = root_sdt(rsdt, xsdt, usize::MAX as u64);
    if sdt == 0 {
        return out;
    }
    let Some(len) = read_at::<[u8; 8]>(sdt).map(|h| u32::from_le_bytes([h[4], h[5], h[6], h[7]]))
    else {
        return out;
    };
    let Some(header_size) = len.checked_sub(36) else {
        return out;
    };
    if !addressable(sdt, u64::from(len)) {
        return out;
    }
    for i in 0..header_size as usize / entry_size {
        let ptr = sdt + 36 + (i * entry_size) as u64;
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
        let Some(entries_size) = mcfg_len.checked_sub(44) else {
            continue;
        };
        if !addressable(table, mcfg_len) {
            continue;
        }
        for i in 0..entries_size / 16 {
            let entry = table + 44 + i * 16;
            let Some(e) = read_at::<[u8; 16]>(entry) else {
                break;
            };
            let Some(region) = mcfg_region(e) else {
                continue;
            };
            if region
                .byte_len()
                .is_some_and(|size| addressable(region.base, size))
                && out.push(region).is_err()
            {
                log::warn!("MCFG exceeds {MAX_ECAM_REGIONS} allocations; using legacy PCI");
                return Vec::new();
            }
        }
    }
    out
}

/// Locate the coreboot table header (checking `hint`, then `0x0000..0x1000` and `0xF0000..0x100000`).
fn find_header(hint: u64) -> Option<u64> {
    let check = |addr: u64| -> bool {
        let Some(hdr) = read_at::<LbHeader>(addr) else {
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
///
/// # Safety
/// A nonzero hint and any table pointers must refer to readable memory. The
/// legacy low-memory locations used by the fallback scan must also be readable.
pub unsafe fn parse_tables<const N: usize>(hint: u64) -> CorebootTables<N> {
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

        let Some(table_start) = hdr_addr.checked_add(u64::from(hdr.header_bytes.get())) else {
            break;
        };
        let table_len = u64::from(hdr.table_bytes.get());
        let Some(table_end) = table_start.checked_add(table_len) else {
            break;
        };
        if !addressable(table_start, table_len) {
            break;
        }
        let mut cursor = table_start;
        let mut forwarded = None;

        while table_end - cursor >= 8 {
            let rec_bytes = unsafe { core::slice::from_raw_parts(cursor as *const u8, 8) };
            let Ok((rec, _)) = LbRecord::read_from_prefix(rec_bytes) else {
                break;
            };
            let rec_size = rec.size.get();
            if rec_size < 8 || u64::from(rec_size) > table_end - cursor {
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
                    while !out.memory_map.is_full() && entry_off + entry_size <= rec_size as usize {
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
                            // coreboot has set its console up already.
                            mmio_init_policy: MmioInitPolicy::Inherit,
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
            if !addressable(next, core::mem::size_of::<LbHeader>() as u64) || next == 0 {
                break;
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonzero_bus_start() {
        assert_eq!(ecam_base(0, 1), None);
        assert_eq!(ecam_base(0xb000_0000, 0x40), Some(0xb400_0000));
        assert_eq!(ecam_base(0xffff_ffff_fff0_0000, 1), None);
    }

    #[test]
    fn inclusive_address_space_limits() {
        let max = u64::from(u32::MAX);
        assert!(!addressable_under(0, 0, max));
        assert!(addressable_under(max - 0xff, 0x100, max));
        assert!(!addressable_under(max - 0xff, 0x101, max));
        assert!(!addressable_under(u64::MAX, 2, u64::MAX));
    }

    #[test]
    fn high_xsdt_falls_back_to_rsdt_on_i686() {
        let high = Some(0x1_0000_1000);
        assert_eq!(root_sdt(0x1000, high, u64::from(u32::MAX)), (0x1000, 4));
        assert_eq!(root_sdt(0x1000, high, u64::MAX), (0x1_0000_1000, 8));
    }
}
