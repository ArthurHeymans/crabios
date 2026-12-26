//! Boot entries: everything crabios can boot, found once the BIOS services
//! are installed, and the menu that boots one of them.

mod cp437;
mod menu;
mod terminal;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::num::NonZeroU8;

use crabefi_drivers::drivers::serial;
use crabefi_drivers::drivers::storage::{self, StorageDevice};
use crabefi_drivers::time::Timeout;

use crate::bios::{display, int13, int19, kbd};
#[cfg(all(feature = "native-boot", target_arch = "x86_64"))]
use crate::linux_boot::{self, LinuxBootFailure, LinuxEntry};
use menu::{Key, Menu, Step};
use terminal::Terminal;

/// Whether [`Installed::boot`](crate::Installed::boot) lets the user choose
/// what to boot.
#[derive(Clone, Copy, Debug)]
pub enum BootMenu {
    /// Boot the entries in order without showing a menu.
    Off,
    /// With more than one entry, show a menu on the screen and the serial
    /// console, and boot the highlighted entry after `seconds` without
    /// input. A single entry boots at once.
    Countdown { seconds: NonZeroU8 },
}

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

/// Most entries kept; the menu shows 15 at a time.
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

impl menu::Item for BootEntry {
    fn title(&self) -> &str {
        &self.title
    }

    fn detail(&self) -> &str {
        &self.detail
    }
}

/// Throw away pending keys, including ones still arriving within
/// `settle_ms` (the LF after a serial terminal's CR).
fn discard_keys(settle_ms: u64) {
    let settle = Timeout::from_ms(settle_ms);
    let mut seg = kbd::PhysSeg40;
    loop {
        kbd::poll_devices();
        // One poll takes no more than the key buffer holds.
        if kbd::pop(&mut seg).is_some() {
            while kbd::pop(&mut seg).is_some() {}
        } else if settle.is_expired() {
            return;
        }
        core::hint::spin_loop();
    }
}

/// The text screen and the serial console, owned by the menu while this
/// lives. Logging is off meanwhile: a log line on the serial console would
/// scroll the terminal under the menu. Dropping it blanks both screens for
/// what boots next, discards keys meant for the menu, and restores logging.
struct Console {
    terminal: Terminal,
    log_level: log::LevelFilter,
}

impl Console {
    fn enter() -> Self {
        let log_level = log::max_level();
        log::set_max_level(log::LevelFilter::Off);
        Self {
            terminal: Terminal::enter(&mut serial::write_byte),
            log_level,
        }
    }

    fn draw(&mut self, frame: &display::TextScreen) {
        display::present(frame);
        self.terminal.draw(frame, &mut serial::write_byte);
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        display::reset();
        self.terminal.leave(&mut serial::write_byte);
        discard_keys(20);
        log::set_max_level(self.log_level);
    }
}

/// What the menu decided.
enum Choice<'a> {
    /// The user chose this entry.
    Entry(&'a BootEntry),
    /// The countdown ran out: boot from this index on.
    From(usize),
}

/// Show `menu` until it decides.
fn choose<'a>(menu: &mut Menu<'a, BootEntry>) -> Choice<'a> {
    let mut console = Console::enter();
    console.draw(&menu.render());
    // Count from when the menu is visible: a slow serial console can take
    // seconds to draw the first frame.
    let mut second = Timeout::from_ms(1000);
    let mut seg = kbd::PhysSeg40;
    loop {
        kbd::poll_devices();
        let step = if let Some(key) = kbd::pop(&mut seg) {
            menu.key(Key::from_bios(key))
        } else if second.is_expired() {
            second = Timeout::from_ms(1000);
            menu.tick()
        } else {
            core::hint::spin_loop();
            continue;
        };
        match step {
            Step::Wait => {}
            Step::Redraw => console.draw(&menu.render()),
            Step::Boot(entry) => return Choice::Entry(entry),
            Step::Autoboot(start) => return Choice::From(start),
        }
    }
}

/// Boot one of `entries` as `policy` says; reset (or halt) if none boots.
pub fn run(entries: &[BootEntry], policy: BootMenu) -> ! {
    let BootMenu::Countdown { seconds } = policy else {
        boot_in_order(entries, 0)
    };
    let Some(mut menu) = Menu::new(entries, seconds) else {
        boot_in_order(entries, 0)
    };

    // Keys pressed during POST are not menu input.
    discard_keys(0);

    loop {
        match choose(&mut menu) {
            Choice::Entry(entry) => {
                let failure = entry.boot();
                log::warn!("{} did not boot: {}", entry.title, failure);
                menu.failed(format!("{failure}"));
            }
            Choice::From(start) => boot_in_order(entries, start),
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
