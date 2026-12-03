//! Standalone coreboot payload binary for `crabios`.

#![no_std]
#![no_main]
#![deny(unsafe_op_in_unsafe_fn)]

mod entry32;
mod tables;

use core::fmt::Write;
use core::panic::PanicInfo;

use crabefi_drivers::arch::x86_64::rdtsc;
use crabefi_drivers::drivers::serial;
use crabios_core::{PlatformConfig, Timer};

unsafe extern "C" {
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
            let mut out = SerialWriter;
            let _ = writeln!(out, "[crabios {:5}] {}", record.level(), record.args());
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

struct TscTimer {
    freq_hz: u64,
}

impl Timer for TscTimer {
    fn current_ticks(&self) -> u64 {
        rdtsc()
    }

    fn ticks_per_second(&self) -> u64 {
        self.freq_hz
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rust_main(coreboot_table_hint: u64) -> ! {
    serial::init_from_config(&serial::SerialConfig {
        mmio: false,
        baseaddr: serial::COM1 as u64,
        baud: 115_200,
        regwidth: 1,
        input_hertz: 0,
    });
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(log::LevelFilter::Info);

    // Calibrate TSC using ACPI PM timer (or fallback 2 GHz on QEMU).
    crabefi_drivers::time::init(None);
    let timer = TscTimer {
        freq_hz: crabefi_drivers::time::counter_frequency().max(1_000_000),
    };

    let cb = tables::parse_tables(coreboot_table_hint);
    assert!(
        !cb.memory_map.is_empty(),
        "failed to parse coreboot memory map (hint={:#x})",
        coreboot_table_hint
    );

    let fw_start = (&raw const __firmware_start) as u64;
    let fw_end = (&raw const __firmware_end) as u64;
    let pml4_phys = (&raw const PML4) as u64;

    let mut no_platform_blocks: [&mut dyn crabios_core::BlockDevice; 0] = [];
    let config = PlatformConfig {
        memory_map: cb.memory_map.as_slice(),
        timer: &timer,
        firmware_region: (fw_start, fw_end),
        pml4_phys,
        framebuffer: cb.framebuffer,
        debug_output: None,
        pci_ecam_regions: &[],
        block_devices: &mut no_platform_blocks,
        reset: None,
        native_boot: Some(crabios_core::NativeBootConfig {
            try_before_mbr: true,
            acpi_rsdp: None,
        }),
    };

    crabios_core::init_platform(config)
}

/// Stable panic sink audited by `xtask` (same pattern as `crabefi-runtime-image`).
#[unsafe(no_mangle)]
#[inline(never)]
fn crabios_panic_is_possible() {
    core::hint::black_box(());
}

#[panic_handler]
#[inline(never)]
fn panic(info: &PanicInfo<'_>) -> ! {
    crabios_panic_is_possible();
    let mut out = SerialWriter;
    let _ = writeln!(out, "\n[crabios PANIC] {}", info);
    loop {
        crabefi_drivers::arch::halt();
    }
}
