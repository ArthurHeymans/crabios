//! Boot entries: everything crabios can boot, found once the BIOS services
//! are installed, and booting them.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crabefi_drivers::drivers::storage::{self, StorageDevice};

use crate::bios::{int13, int19};
#[cfg(all(feature = "native-boot", target_arch = "x86_64"))]
use crate::linux_boot::{self, LinuxBootFailure, LinuxEntry};

/// One bootable thing, with the text a menu shows for it.
pub struct BootEntry {
    /// What boots, e.g. a BLS title or the boot loader in an MBR.
    pub title: String,
    /// How and from where, e.g. `MBR · SATA port 0`.
    pub detail: String,
    target: Target,
}

enum Target {
    /// Sector 0 of BIOS drive `0x80..`, run in real mode.
    Mbr(u8),
    /// A kernel booted directly (`native-boot`).
    #[cfg(all(feature = "native-boot", target_arch = "x86_64"))]
    Linux(alloc::boxed::Box<LinuxEntry>),
}

/// Why an entry did not boot.
#[derive(Debug)]
pub enum BootFailure {
    Mbr(int19::MbrBootFailure),
    #[cfg(all(feature = "native-boot", target_arch = "x86_64"))]
    Linux(LinuxBootFailure),
}

impl core::fmt::Display for BootFailure {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Mbr(e) => e.fmt(f),
            #[cfg(all(feature = "native-boot", target_arch = "x86_64"))]
            Self::Linux(e) => e.fmt(f),
        }
    }
}

/// Where [`discover`] looks for entries.
#[derive(Clone, Copy, Debug)]
pub enum Search {
    /// BIOS drives only.
    Mbr,
    /// Direct Linux entries, handed this ACPI RSDP when booted, then BIOS
    /// drives.
    #[cfg(all(feature = "native-boot", target_arch = "x86_64"))]
    LinuxThenMbr { acpi_rsdp: Option<u64> },
    /// Direct Linux entries only: the 16-bit shim could not be installed,
    /// so nothing can run in real mode.
    #[cfg(all(feature = "native-boot", target_arch = "x86_64"))]
    LinuxOnly { acpi_rsdp: Option<u64> },
}

/// Most entries kept.
const MAX_ENTRIES: usize = 64;

fn device_label(devices: &[StorageDevice], drive: u8) -> String {
    int13::drive_storage(drive)
        .and_then(|id| devices.iter().find(|dev| dev.id == id))
        .map(|dev| String::from(dev.label.as_str()))
        .unwrap_or_else(|| format!("drive {drive:#04x}"))
}

/// Every bootable entry, at most [`MAX_ENTRIES`]: direct Linux entries
/// first (when searched for), then BIOS drives whose sector 0 holds boot
/// code, in drive order.
pub fn discover(search: Search) -> Vec<BootEntry> {
    let mut entries = Vec::new();
    let mbr = match search {
        Search::Mbr => true,
        #[cfg(all(feature = "native-boot", target_arch = "x86_64"))]
        Search::LinuxThenMbr { acpi_rsdp } | Search::LinuxOnly { acpi_rsdp } => {
            let mbr = matches!(search, Search::LinuxThenMbr { .. });
            // Leave room for the BIOS drives.
            let drives = if mbr {
                usize::from(int13::drive_count())
            } else {
                0
            };
            let room = MAX_ENTRIES - drives.min(MAX_ENTRIES / 2);
            entries.extend(
                linux_boot::discover(acpi_rsdp, room)
                    .into_iter()
                    .map(|entry| BootEntry {
                        title: entry.title.clone(),
                        detail: format!("{} · {}", entry.source.name(), entry.disk),
                        target: Target::Linux(entry.into()),
                    }),
            );
            mbr
        }
    };

    let devices = storage::devices();
    let drives = (0..int13::drive_count()).map(|idx| 0x80 + idx);
    for drive in drives.filter(|_| mbr) {
        if entries.len() >= MAX_ENTRIES {
            break;
        }
        if let Some(int19::BootSector::Code(loader)) = int19::probe(drive) {
            entries.push(BootEntry {
                title: loader.unwrap_or("Boot sector").into(),
                detail: format!("MBR · {}", device_label(&devices, drive)),
                target: Target::Mbr(drive),
            });
        }
    }
    for entry in &entries {
        log::info!("Boot entry: {} ({})", entry.title, entry.detail);
    }
    entries
}

impl BootEntry {
    /// Boot this entry. Returns only if it could not be started.
    pub fn boot(&self) -> BootFailure {
        log::info!("Booting {} ({})", self.title, self.detail);
        match &self.target {
            Target::Mbr(drive) => BootFailure::Mbr(int19::boot_drive(*drive)),
            #[cfg(all(feature = "native-boot", target_arch = "x86_64"))]
            Target::Linux(entry) => BootFailure::Linux(entry.boot()),
        }
    }
}

/// Try the entry at `start`, then the others in order; reset (or halt) if
/// none boots.
pub fn boot_in_order(entries: &[BootEntry], start: usize) -> ! {
    let (before, from) = entries.split_at(start.min(entries.len()));
    for entry in from.iter().chain(before) {
        let failure = entry.boot();
        log::warn!("{} did not boot: {}", entry.title, failure);
    }
    int19::no_bootable_device()
}
