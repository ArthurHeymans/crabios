//! Staged initialization with three real boundaries:
//!
//! ```ignore
//! Platform::new(memory_map, firmware_regions)
//!     .console(console)?   // -> ConsoleReady: serial registered, one-shot claimed
//!     .plan(config)?       // -> BootPlan: PURE validation + memory layout
//!     .install()?          // -> Installed: irreversible side effects
//!     .boot()              // -> !
//! ```
//!
//! The invariant the stages encode: **all pure input validation finishes
//! before the first irreversible side effect.** `plan` builds the complete
//! memory layout (E820 map, BIOS pool placement, protected ranges) and
//! checks every layout-determining input error while the machine is still
//! untouched — except the serial driver, registered first so those errors
//! are loggable on the *configured* console. `install` then executes the
//! plan; the only errors it can return are shim-install failures, after
//! takeover. A few optional inputs deliberately degrade in `install`
//! instead of erroring: rejected explicit ECAM disables PCI access, and
//! display init filters invalid framebuffer parameters.
//!
//! The one inherently silent failure is an invalid configured console
//! itself: with no usable console there is no channel to report it on, and
//! crabios will not poke at assumed hardware (e.g. a hardcoded COM1) as a
//! fallback — that is a debugging aid, not a production error path.
//! Initialization is one-shot per process: `console` claims the slot, so a
//! second chain is rejected before it can re-register drivers or touch
//! global state (heap, E820 map, IVT) that cannot be torn down.

use crabefi_drivers::dma::PAGE_SIZE;
use crabefi_drivers::drivers::{keyboard_common, pci, serial, storage};
use crabefi_drivers::time;
use crabefi_memmap::MemoryRegion;
use heapless::Vec;

use crate::bios;
use crate::bios::e820::{E820Error, E820Map, MAX_PLATFORM_REGIONS};
use crate::cpu;
use crate::platform::{
    BlockDevice, Console, FramebufferConfig, LegacyRegion, PciEcamRegion, PhysRange, ResetHandler,
    Timer,
};
use crate::shim16::{self, InstallError as ShimInstallError};

/// Maximum caller-supplied firmware regions. Together with the low-memory
/// reservation and the BIOS pool they must fit `e820::MAX_RESERVATIONS`.
pub const MAX_FIRMWARE_REGIONS: usize = 6;
const MAX_PROTECTED: usize = bios::e820::MAX_RESERVATIONS;
const MAX_RESERVED: usize = 2 + MAX_FIRMWARE_REGIONS;
// The layout arithmetic above assumes the E820 builder accepts this many
// reservations; fail compilation if that ever changes underneath us.
const _: () = assert!(MAX_RESERVED <= bios::e820::MAX_RESERVATIONS);

/// Legacy BIOS area reserved in E820: EBDA through the end of the F-segment.
const LOW_RESERVED: PhysRange = match PhysRange::new(bios::EBDA_PHYS, 0x10_0000) {
    Some(range) => range,
    None => panic!("LOW_RESERVED is a valid static range"),
};

/// One-shot guard, claimed by the console stage before any other side
/// effect (see module docs).
static STARTED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Seals the `Installed` token: embedders can only obtain it by walking
/// the chain, never by constructing it directly.
struct Private(());

/// Failure of the console stage. `InvalidConsoleUart` is detected before
/// the one-shot slot is claimed or any driver is registered, so it can be
/// retried with a corrected console; `AlreadyStarted` means a previous
/// chain owns the machine and this one touched nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleError {
    /// A previous initialization chain already claimed this process.
    AlreadyStarted,
    /// MMIO serial console whose register window does not fit in the
    /// addressable physical space. (Previously this silently booted with
    /// no serial console.)
    InvalidConsoleUart {
        /// Base address of the UART as supplied.
        baseaddr: u64,
    },
}

/// Failure of the pure planning stage. Nothing has been touched beyond
/// serial-driver registration, so the embedder can log and fall back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    /// Memory map has more regions than the E820 builder accepts.
    TooManyRegions {
        /// Number of regions supplied.
        count: usize,
        /// Maximum accepted.
        max: usize,
    },
    /// More firmware regions than [`MAX_FIRMWARE_REGIONS`].
    TooManyFirmwareRegions {
        /// Number of regions supplied.
        count: usize,
        /// Maximum accepted.
        max: usize,
    },
    /// No suitably large RAM range below 4 GiB for the BIOS pool.
    NoPool {
        /// Required pool size in bytes.
        size: u64,
    },
    /// PML4 physical address at or above 4 GiB (x86-64 only).
    InvalidPml4 {
        /// Address as supplied.
        addr: u64,
    },
    /// Building the E820 map failed.
    E820(E820Error),
}

impl From<E820Error> for ConfigError {
    fn from(e: E820Error) -> Self {
        ConfigError::E820(e)
    }
}

/// Failure while installing an already-validated plan. The machine is
/// taken over (descriptor tables, heap, E820 map are live); only shim
/// installation can fail at this point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallError {
    /// Installing the 16-bit shim failed.
    Shim(ShimInstallError),
}

impl From<ShimInstallError> for InstallError {
    fn from(e: ShimInstallError) -> Self {
        InstallError::Shim(e)
    }
}

/// Select a 4 KiB-aligned `size`-byte RAM range below 4 GiB, preferring the
/// highest. `map` must already have firmware and low-memory reservations
/// carved out as non-RAM, and stays at least 16 MiB clear of low memory
/// for bootloaders/kernels.
fn find_reserved_pool(map: &E820Map, size: u64) -> Option<u64> {
    const MIN_BASE: u64 = 0x0100_0000;
    const MAX_END: u64 = 0x1_0000_0000; // Stay below 4 GiB for 32-bit DMA & trampoline.

    let mut best: Option<u64> = None;
    for e in bios::e820::ram(map) {
        let r_start = e.start().max(MIN_BASE);
        let r_end = e.end().min(MAX_END);
        if r_end <= r_start || r_end - r_start < size {
            continue;
        }
        let base = (r_end - size) & !(PAGE_SIZE - 1);
        if base >= r_start && best.is_none_or(|b| base > b) {
            best = Some(base);
        }
    }
    best
}

/// The pure part of console setup: MMIO window range check, no side
/// effects. Split from [`init_console`] so `Platform::console` can reject
/// a bad config before claiming the one-shot slot.
fn validate_console(console: &Console) -> Result<(), ConsoleError> {
    if let Console::Uart(cfg) = console
        && cfg.mmio
        && !crate::phys_range_fits(cfg.baseaddr, 8 * u64::from(cfg.regwidth.max(1)))
    {
        return Err(ConsoleError::InvalidConsoleUart {
            baseaddr: cfg.baseaddr,
        });
    }
    Ok(())
}

/// Initialize the serial console. Returns the I/O-port base to publish in
/// the BIOS Data Area, if the console is an I/O-port UART.
fn init_console(console: Console) -> Option<u16> {
    match console {
        Console::None => None,
        Console::Uart(cfg) => {
            serial::init_from_config(&cfg);
            (!cfg.mmio).then_some(cfg.baseaddr as u16)
        }
        Console::Platform(out) => {
            // SAFETY: `out` is `'static` and lives for the firmware lifetime.
            unsafe { serial::init_from_platform_raw(out) };
            None
        }
    }
}

/// Time source for driver delays, chosen once in [`Config`].
pub enum TimeSource {
    /// Platform-provided monotonic timer. The drivers keep it: BIOS services
    /// still use it after boot.
    Platform(&'static dyn Timer),
    /// Calibrate the TSC (against the ACPI PM timer when the RSDP in
    /// [`Config::acpi_rsdp`] is given).
    CalibrateTsc,
}

/// Everything the plan/install stages need beyond the memory map and
/// firmware regions supplied to [`Platform::new`].
pub struct Config<'a> {
    /// Time source for driver delays.
    pub time: TimeSource,
    /// Optional linear framebuffer (GOP-style text rendering + VBE).
    pub framebuffer: Option<FramebufferConfig>,
    /// Optional PCIe ECAM regions (falls back to legacy 0xCF8/0xCFC if empty).
    pub pci_ecam_regions: &'a [PciEcamRegion],
    /// Platform-provided block devices registered alongside PCI/USB
    /// storage. Must be `'static`: the driver registry stores raw
    /// pointers to them for the whole firmware lifetime (callers pass
    /// e.g. `&mut []` or a leaked/static device list).
    pub block_devices: &'static mut [&'static mut dyn BlockDevice],
    /// Chipset control for the F-segment (see [`LegacyRegion`]).
    pub legacy_region: Option<&'a dyn LegacyRegion>,
    /// Reset handler used when no bootable device is found.
    pub reset: &'static dyn ResetHandler,
    /// Whether [`Installed::boot`] shows a boot menu.
    pub boot_menu: crate::boot::BootMenu,
    /// ACPI RSDP physical address. Single source for both TSC calibration
    /// (with [`TimeSource::CalibrateTsc`]) and the legacy F-segment copy.
    pub acpi_rsdp: Option<u64>,
    /// SMBIOS 2.x/3.x entry point physical address, copied to the F-segment.
    pub smbios_entry: Option<u64>,
    /// Physical address of the 64-bit identity-mapped PML4 (< 4 GiB) used by
    /// the 16-bit <-> 64-bit BIOS trampoline.
    #[cfg(target_arch = "x86_64")]
    pub pml4_phys: u64,
    /// x86-64 `native-boot` feature: offer BLS/GRUB Linux entries, booted
    /// directly via `crabefi-boot`, ahead of legacy MBR boot.
    #[cfg(all(feature = "native-boot", target_arch = "x86_64"))]
    pub try_native_boot: bool,
}

/// Pure, complete memory layout: final E820 map (pool reserved), the pool
/// range itself, and the ranges crabios owns. Built once by
/// [`ConsoleReady::plan`]; `install` only executes it.
struct MemoryPlan {
    map: E820Map,
    pool: PhysRange,
    protected: Vec<PhysRange, MAX_PROTECTED>,
}

impl MemoryPlan {
    fn build(
        memory_map: &[MemoryRegion],
        firmware_regions: &[PhysRange],
    ) -> Result<Self, ConfigError> {
        if memory_map.len() > MAX_PLATFORM_REGIONS {
            return Err(ConfigError::TooManyRegions {
                count: memory_map.len(),
                max: MAX_PLATFORM_REGIONS,
            });
        }
        if firmware_regions.len() > MAX_FIRMWARE_REGIONS {
            return Err(ConfigError::TooManyFirmwareRegions {
                count: firmware_regions.len(),
                max: MAX_FIRMWARE_REGIONS,
            });
        }

        // Preliminary map (low-memory + firmware carved out) to place the pool.
        let mut reserved: Vec<PhysRange, MAX_RESERVED> = Vec::new();
        let _ = reserved.push(LOW_RESERVED);
        for range in firmware_regions {
            let _ = reserved.push(*range);
        }
        let preliminary = bios::e820::build(memory_map, &reserved)?;
        let pool_base = find_reserved_pool(&preliminary, crate::allocator::TOTAL_POOL_SIZE).ok_or(
            ConfigError::NoPool {
                size: crate::allocator::TOTAL_POOL_SIZE,
            },
        )?;
        // Cannot overflow: the pool lies below 4 GiB by construction.
        let pool = PhysRange::new(pool_base, pool_base + crate::allocator::TOTAL_POOL_SIZE).ok_or(
            ConfigError::NoPool {
                size: crate::allocator::TOTAL_POOL_SIZE,
            },
        )?;
        let _ = reserved.push(pool);
        let map = bios::e820::build(memory_map, &reserved)?;

        let mut protected: Vec<PhysRange, MAX_PROTECTED> = Vec::new();
        for range in firmware_regions {
            let _ = protected.push(*range);
        }
        let _ = protected.push(pool);

        Ok(Self {
            map,
            pool,
            protected,
        })
    }
}

/// First stage: raw embedder inputs, nothing validated or touched yet.
pub struct Platform<'a> {
    memory_map: &'a [MemoryRegion],
    firmware_regions: &'a [PhysRange],
}

/// After [`Platform::console`]: serial driver registered (if a console
/// was supplied) and the one-shot slot claimed. Nothing else touched.
pub struct ConsoleReady<'a> {
    memory_map: &'a [MemoryRegion],
    firmware_regions: &'a [PhysRange],
    com_port: Option<u16>,
}

/// After [`ConsoleReady::plan`]: the memory layout and trampoline inputs
/// are validated. Only the serial driver has been registered.
pub struct BootPlan<'a> {
    cfg: Config<'a>,
    plan: MemoryPlan,
    com_port: Option<u16>,
}

/// After [`BootPlan::install`]: drivers enumerated, 16-bit shim and IVT
/// installed, nothing booted yet. The only remaining transition is
/// [`Installed::boot`];
/// dropping this token without booting leaves the IVT live, so embedders
/// must either boot or not start — it is `#[must_use]`.
///
/// Deliberately `!Send`/`!Sync`: `boot()` (and every BIOS call after it)
/// runs on the CPU that installed the BIOS and reaches the registered
/// block devices, which need not be `Send`. Moving this token to another
/// thread would lose that affinity while looking perfectly safe.
#[must_use = "crabios services are installed; call .boot()"]
pub struct Installed {
    search: crate::boot::Search,
    menu: crate::boot::BootMenu,
    _private: Private,
    _thread_affinity: core::marker::PhantomData<alloc::rc::Rc<()>>,
}

impl<'a> Platform<'a> {
    /// Start initialization from the embedder's raw memory map and the list
    /// of its own live regions (image, heap, stack, …) that neither the
    /// BIOS pool nor a booted OS may overwrite.
    pub fn new(memory_map: &'a [MemoryRegion], firmware_regions: &'a [PhysRange]) -> Self {
        Self {
            memory_map,
            firmware_regions,
        }
    }

    /// Claim the one-shot slot and register the serial console. First, so
    /// every later stage error is loggable on the configured console. A
    /// second chain is refused here, before it can re-register drivers on
    /// a live BIOS.
    pub fn console(self, console: Console) -> Result<ConsoleReady<'a>, ConsoleError> {
        // Validate before claiming the one-shot slot: an invalid console
        // config must be retryable (nothing was touched), while a second
        // chain must be refused before it re-registers drivers.
        validate_console(&console)?;
        if STARTED.swap(true, core::sync::atomic::Ordering::SeqCst) {
            return Err(ConsoleError::AlreadyStarted);
        }
        let com_port = init_console(console);
        Ok(ConsoleReady {
            memory_map: self.memory_map,
            firmware_regions: self.firmware_regions,
            com_port,
        })
    }
}

impl<'a> ConsoleReady<'a> {
    /// Compute the layout without touching global state. Failure consumes the
    /// one-shot attempt: the embedder can log and fall back, but not retry.
    pub fn plan(self, cfg: Config<'a>) -> Result<BootPlan<'a>, ConfigError> {
        #[cfg(target_arch = "x86_64")]
        if cfg.pml4_phys == 0
            || !cfg.pml4_phys.is_multiple_of(PAGE_SIZE)
            || cfg.pml4_phys > u32::MAX as u64
        {
            return Err(ConfigError::InvalidPml4 {
                addr: cfg.pml4_phys,
            });
        }
        let plan = MemoryPlan::build(self.memory_map, self.firmware_regions)?;
        Ok(BootPlan {
            cfg,
            plan,
            com_port: self.com_port,
        })
    }
}

impl<'a> BootPlan<'a> {
    /// Execute the plan: descriptor tables, BDA, timer, heap/pool, final
    /// E820 map, drivers, shim, IVT.
    pub fn install(self) -> Result<Installed, InstallError> {
        cpu::init();
        bios::init_bda(self.com_port);
        log::info!(
            "=== crabios starting ({}-bit Rust BIOS + 16-bit real-mode shim) ===",
            usize::BITS
        );
        match self.cfg.time {
            TimeSource::Platform(timer) => time::init_from_platform(timer),
            TimeSource::CalibrateTsc => time::init(self.cfg.acpi_rsdp),
        }

        let pool = self.plan.pool;
        log::info!(
            "Reserved BIOS pool: {:#010x}..{:#010x} ({} MiB)",
            pool.start(),
            pool.end(),
            crate::allocator::TOTAL_POOL_SIZE >> 20
        );
        crate::allocator::init(pool.start());
        bios::e820::install(self.plan.map, self.plan.protected);

        bios::display::init(self.cfg.framebuffer);
        bios::int19::set_reset_handler(self.cfg.reset);

        if !self.cfg.pci_ecam_regions.is_empty()
            && pci::set_ecam_regions(self.cfg.pci_ecam_regions).is_err()
        {
            log::warn!("Invalid explicit ECAM configuration; PCI access unavailable");
        }
        pci::init();
        pci::bind_drivers(|_| true);
        // Let USB enumeration finish so USB disks exist before INT 13h drives
        // are snapshotted below.
        crabefi_drivers::drivers::usb::settle_buses();
        if !self.cfg.block_devices.is_empty() {
            // SAFETY: `register_platform_block_devices` stores raw pointers
            // to the devices for the firmware lifetime and transmutes them
            // to `'static` internally. That is sound here because
            // `Config::block_devices` is already `'static mut`: the
            // embedder has handed over exclusively-owned, forever-lived
            // devices, so nothing can reclaim or mutate them underneath
            // the registry — including on the shim-error path below, which
            // is precisely why borrowed devices are not accepted.
            unsafe {
                storage::register_platform_block_devices(self.cfg.block_devices);
            }
        }
        // Initializes the PS/2 controller and registers its keyboard, so
        // `kbd::poll_devices` reads it alongside USB HID keyboards.
        keyboard_common::init();

        bios::set_hard_disk_count(bios::int13::init_drives());

        let tables = shim16::LegacyTables {
            acpi_rsdp: self.cfg.acpi_rsdp,
            smbios_entry: self.cfg.smbios_entry,
        };
        let shim = shim16::install(
            #[cfg(target_arch = "x86_64")]
            self.cfg.pml4_phys,
            crate::dispatch::crabios_dispatch,
            self.cfg.legacy_region.unwrap_or(&crate::platform::IntelPam),
            &tables,
        );

        #[cfg(all(feature = "native-boot", target_arch = "x86_64"))]
        let search = match (self.cfg.try_native_boot, shim) {
            (true, Ok(shim)) => {
                install_legacy(shim);
                crate::boot::Search::LinuxThenMbr {
                    acpi_rsdp: self.cfg.acpi_rsdp,
                }
            }
            // Direct Linux boot needs none of the real-mode services.
            (true, Err(e)) => {
                log::error!(
                    "Cannot install the 16-bit shim ({e:?}); offering direct Linux boot only"
                );
                crate::boot::Search::LinuxOnly {
                    acpi_rsdp: self.cfg.acpi_rsdp,
                }
            }
            (false, shim) => {
                install_legacy(shim?);
                crate::boot::Search::Mbr
            }
        };
        #[cfg(not(all(feature = "native-boot", target_arch = "x86_64")))]
        let search = {
            install_legacy(shim?);
            crate::boot::Search::Mbr
        };

        Ok(Installed {
            search,
            menu: self.cfg.boot_menu,
            _private: Private(()),
            _thread_affinity: core::marker::PhantomData,
        })
    }
}

/// Point the IVT at the installed shim and start the PIC.
fn install_legacy((hdr, fseg_data): (shim16::ShimHeader, shim16::FsegData)) {
    bios::int10::set_fseg_data(fseg_data);
    bios::install_ivt(&hdr);
    bios::pic::init();
    log::info!("Installed 16-bit BIOS shim at 0xF0000 and initialized IVT/BDA/PIC");
}

impl Installed {
    /// Find the boot entries (direct Linux entries with `native-boot`,
    /// then BIOS drives with boot code) and boot one: the choice from the
    /// boot menu, or else the first entry that starts (see
    /// [`BootMenu`](crate::BootMenu)). Never returns: if nothing boots, the
    /// reset handler (required by [`Config`]) takes over.
    pub fn boot(self) -> ! {
        let entries = crate::boot::discover(self.search);
        crate::boot::run(&entries, self.menu)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ram(base: u64, size: u64) -> MemoryRegion {
        MemoryRegion {
            base,
            size,
            region_type: crabefi_memmap::RegionType::Ram,
        }
    }

    struct NoReset;

    impl ResetHandler for NoReset {
        fn reset(&self) -> ! {
            loop {
                core::hint::spin_loop();
            }
        }
    }

    static NO_RESET: NoReset = NoReset;

    fn test_cfg<'a>() -> Config<'a> {
        Config {
            time: TimeSource::CalibrateTsc,
            framebuffer: None,
            pci_ecam_regions: &[],
            block_devices: &mut [],
            legacy_region: None,
            reset: &NO_RESET,
            boot_menu: crate::BootMenu::Off,
            acpi_rsdp: None,
            smbios_entry: None,
            #[cfg(target_arch = "x86_64")]
            pml4_phys: 0x10_0000,
            #[cfg(all(feature = "native-boot", target_arch = "x86_64"))]
            try_native_boot: false,
        }
    }

    #[test]
    fn memory_plan_pool_is_disjoint_and_reserved() {
        let fw = PhysRange::new(0x7000_0000, 0x7100_0000).unwrap();
        let plan = MemoryPlan::build(&[ram(0x10_0000, 0x7FF0_0000)], &[fw]).unwrap();
        assert!(plan.pool.start() >= 0x100_0000);
        assert!(plan.pool.end() <= fw.start() || plan.pool.start() >= fw.end());
        assert!(plan.protected.contains(&fw));
        for probe in [plan.pool.start(), fw.start()] {
            let entry = plan
                .map
                .iter()
                .find(|e| e.base <= probe && probe < e.base + e.size)
                .expect("probe inside a mapped entry");
            assert_eq!(entry.region_type, crabefi_memmap::RegionType::Reserved);
        }

        // Below the 16 MiB pool floor there is no placement: the pure
        // plan stage reports NoPool before anything was touched. (A QEMU
        // version of this scenario is unreachable with the base coreboot
        // ROMs: at 32 MiB coreboot itself refuses to load the payload.)
        assert_eq!(
            MemoryPlan::build(&[ram(0, 0x100_0000)], &[]).err(),
            Some(ConfigError::NoPool {
                size: crate::allocator::TOTAL_POOL_SIZE,
            })
        );
    }

    #[test]
    fn plan_validates_counts_and_console_claims_the_slot() {
        // Count validation in the pure layer (no slot claimed).
        let raw = [ram(0, 0x1000); MAX_PLATFORM_REGIONS + 1];
        assert_eq!(
            MemoryPlan::build(&raw, &[]).err(),
            Some(ConfigError::TooManyRegions {
                count: MAX_PLATFORM_REGIONS + 1,
                max: MAX_PLATFORM_REGIONS,
            })
        );

        // One-shot claim happens at the console stage; an invalid PML4
        // is then rejected by the pure plan stage.
        let one = [ram(0, 64 << 20)];
        let ready = Platform::new(&one, &[]).console(Console::None).unwrap();
        #[cfg(target_arch = "x86_64")]
        assert_eq!(
            ready
                .plan(Config {
                    pml4_phys: 0,
                    ..test_cfg()
                })
                .err(),
            Some(ConfigError::InvalidPml4 { addr: 0 })
        );
        #[cfg(not(target_arch = "x86_64"))]
        let _ = ready.plan(test_cfg()).unwrap();

        // Second chain is refused at the console stage, before it can
        // re-register drivers on a live BIOS.
        assert_eq!(
            Platform::new(&one, &[]).console(Console::None).err(),
            Some(ConsoleError::AlreadyStarted)
        );
    }
}
