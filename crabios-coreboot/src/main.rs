//! Standalone coreboot payload binary for `crabios`.

#![no_std]
#![no_main]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg_attr(target_arch = "x86", path = "entry_pm.rs")]
mod entry32;

use core::fmt::Write;
use core::panic::PanicInfo;

use core::num::NonZeroU8;
use crabefi_drivers::arch::x86::io;
use crabefi_drivers::drivers::serial;

use crabios_core::{
    BootMenu, Config, Console, MmioInitPolicy, PhysRange, Platform, ResetHandler, SerialConfig,
    TimeSource,
};
use crabios_coreboot::tables;

unsafe extern "C" {
    #[cfg(target_arch = "x86_64")]
    static PML4: u8;
    static __firmware_start: u8;
    static __firmware_end: u8;
}

struct SerialLogger;

impl log::Log for SerialLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Info
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            let _ = writeln!(
                SerialWriter,
                "[crabios {:5}] {}",
                record.level(),
                record.args()
            );
        }
    }

    fn flush(&self) {}
}

struct SerialWriter;

impl Write for SerialWriter {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                serial::write_byte(b'\r');
            }
            serial::write_byte(b);
        }
        Ok(())
    }
}

static LOGGER: SerialLogger = SerialLogger;

/// Reset via the chipset reset control register (0xCF9), falling back to the
/// keyboard controller pulse.
struct ChipsetReset;

impl ResetHandler for ChipsetReset {
    fn reset(&self) -> ! {
        // SAFETY: standard x86 reset ports; we are about to reset anyway.
        unsafe {
            io::outb(0xCF9, 0x02);
            io::outb(0xCF9, 0x06);
            io::outb(0x64, 0xFE);
        }
        crabios_core::halt_forever()
    }
}

static RESET: ChipsetReset = ChipsetReset;

/// Seconds the boot menu waits before booting the highlighted entry.
const BOOT_MENU_SECONDS: NonZeroU8 = NonZeroU8::new(3).unwrap();

/// COM1, used when coreboot does not describe its console UART.
const DEFAULT_SERIAL: SerialConfig = SerialConfig {
    mmio: false,
    baseaddr: 0x3F8,
    baud: 115_200,
    regwidth: 1,
    input_hertz: 0,
    mmio_init_policy: MmioInitPolicy::Program,
};

/// Log an init-stage failure and stop. Policy lives here, at the payload
/// edge: `crabios-core` returns the error instead of halting. Goes through
/// the serial driver, which the console stage registers first; the one
/// failure with no channel (an invalid configured console) is inherently
/// silent — no fallback pokes at assumed hardware.
fn fatal<E: core::fmt::Debug>(error: E) -> ! {
    let _ = writeln!(SerialWriter, "\n[crabios init failed] {error:?}");
    crabios_core::halt_forever()
}

fn unwrap_stage<T, E: core::fmt::Debug>(stage: Result<T, E>) -> T {
    match stage {
        Ok(value) => value,
        Err(error) => fatal(error),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rust_main(coreboot_table_hint: usize) -> ! {
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(log::LevelFilter::Info);

    // SAFETY: coreboot supplied the table pointer and referenced tables in
    // identity-mapped memory; the fallback scan uses fixed BIOS locations.
    let cb = unsafe {
        tables::parse_tables::<{ crabios_core::MAX_PLATFORM_REGIONS + 1 }>(
            coreboot_table_hint as u64,
        )
    };

    let fw_start = (&raw const __firmware_start) as u64;
    let fw_end = (&raw const __firmware_end) as u64;
    let windows = [PhysRange::new(fw_start, fw_end).expect("linker firmware range")];

    let ready = unwrap_stage(
        Platform::new(cb.memory_map.as_slice(), &windows)
            .console(Console::Uart(cb.serial.unwrap_or(DEFAULT_SERIAL))),
    );
    let ecam = cb
        .acpi_rsdp
        .map(|addr| unsafe { tables::mcfg_regions(addr) })
        .unwrap_or_default();
    let plan = unwrap_stage(ready.plan(Config {
        time: TimeSource::CalibrateTsc,
        framebuffer: cb.framebuffer,
        pci_ecam_regions: &ecam,
        block_devices: &mut [],
        legacy_region: None,
        reset: &RESET,
        boot_menu: BootMenu::Countdown {
            seconds: BOOT_MENU_SECONDS,
        },
        acpi_rsdp: cb.acpi_rsdp,
        smbios_entry: cb.smbios_entry,
        #[cfg(target_arch = "x86_64")]
        pml4_phys: (&raw const PML4) as u64,
        // `try_native_boot` exists when crabios-core is built with
        // its default `native-boot` feature (always for this
        // crate) on x86_64; key on arch alone, as before.
        #[cfg(target_arch = "x86_64")]
        try_native_boot: true,
    }));
    let bios = unwrap_stage(plan.install());
    bios.boot()
}

/// Only reachable in builds without `-C panic=immediate-abort` (e.g. a plain
/// `cargo build`); the release image built by `xtask` aborts with `ud2`,
/// which the IDT installed by `crabios_core::cpu` reports.
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    let _ = writeln!(SerialWriter, "\n[crabios PANIC] {}", info);
    crabios_core::halt_forever()
}
