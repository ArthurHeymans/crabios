# crabios

A legacy x86 BIOS implementation written in Rust, designed as both a reusable `no_std` library and a standalone coreboot payload.

`crabios` shares its hardware drivers (`crabefi-drivers`), memory map types (`crabefi-memmap`), framebuffer primitives (`crabefi-ui`), and optional direct Linux boot support (`crabefi-boot`) with [CrabEFI](https://github.com/ArthurHeymans/CrabEFI).

## Architecture

Instead of running firmware logic in 16-bit real mode, `crabios` keeps almost the entire BIOS in 64-bit long mode Rust code:

- **16-bit F-segment shim (`0xF0000`)**: A small real-mode assembly stub that the IVT points at. The timer tick (`INT 08h`), `INT 11h`, `INT 12h` and PIC acknowledgement for unused IRQs run directly in real mode.
- **`16↔64` trampoline**: Every other service pushes a register frame onto the *caller's* stack, switches to long mode, calls the Rust dispatcher, and returns. Because each call has its own frame, BIOS calls made from interrupt handlers (e.g. a hooked `INT 1Ch`) are safe. Blocking services such as `INT 16h AH=00h` do not spin in long mode: they return to real mode, briefly enable interrupts so the timer keeps ticking, and retry. The caller's A20 state is preserved.
- **Exceptions are reported, not fatal resets**: `crabios` installs its own GDT and a 64-bit IDT, during initialization and on every entry into long mode. A CPU exception (including a Rust abort, which compiles to `ud2`) is logged with its registers instead of triple-faulting the machine.
- **Legacy platform state**: the 8259 PICs are remapped to the real-mode vectors (`08h`/`70h`), the PIT runs at 18.2 Hz, the local APIC is put in virtual-wire mode, and the ACPI RSDP and SMBIOS entry points are copied into the F-segment, where legacy-booted operating systems look for them.
- **Memory**: the BIOS heap and DMA pages live in a 16 MiB E820-reserved pool below 4 GiB. DMA pages are tracked in a bitmap, so per-transfer buffers (xHCI) are reused. The E820 map is sorted and non-overlapping.

## Supported Services

| Interrupt | Description |
| --- | --- |
| `INT 08h` | PIT tick counter (BDA `0x046C`) with midnight rollover, chains to `INT 1Ch` (real mode) |
| `INT 09h` | Keyboard IRQ: moves keys from the PS/2, USB HID and serial keyboards into the BDA keyboard buffer |
| `INT 10h` | 80x25 text console on VGA text memory and the linear framebuffer (CP437 font): `AH=00h` (text modes only), `01h-03h`, `05h-0Ah` (window scrolling), `0Eh`, `0Fh`, `12h BL=10h`, `13h` (all write modes), `1Ah`, and VESA VBE 2.0 (`AX=4F00h..4F03h`). Teletype and string output is mirrored to the serial console. |
| `INT 11h` | Equipment list (real mode) |
| `INT 12h` | Conventional memory size: 639 KiB (real mode) |
| `INT 13h` | Disks backed by `crabefi-drivers` (NVMe, AHCI/SATA, SDHCI, USB mass storage; 512-byte sectors): `AH=00h-04h`, `08h`, `0Ch`, `0Dh`, `10h`, `11h`, `15h`, EDD 1.1 `41h-44h`, `47h`, `48h` (including 64-bit flat DAP buffers) |
| `INT 15h` | `AX=E820h` memory map, `AX=E801h`, `AH=88h`, A20 gate (`AX=2400h-2403h`) |
| `INT 16h` | Keyboard (`AH=00h-03h`, `05h`, `09h`, `10h-12h`) via the BDA keyboard buffer; PS/2, USB HID, and serial console input (ANSI cursor/function keys decoded) |
| `INT 19h` | Boot the first drive with an MBR signature at `0000:7C00`; without one, wait for a key (or 60 s) and reset through the platform's `ResetHandler`, or halt if there is none |
| `INT 1Ah` | Tick counter (`AH=00h/01h`), RTC time/date (`AH=02h-05h`), PCI BIOS (`AX=B101h-B103h`, `B108h-B10Dh`) |

When the `native-boot` feature is enabled (default), `crabios-core` first looks for Linux kernels on GPT or MBR partitions (FAT, plus ext4 with the `ext4` feature) via BLS entries or `grub.cfg`, and boots them directly with `crabefi-boot`.

## Abort audit

The release payload is built with `-C panic=immediate-abort`, so a panic is a `ud2` that the IDT reports. `xtask` audits the release image: it walks the call graph reachable from the BIOS dispatcher and checks every reachable abort site against [`xtask/panic-audit-allowlist.txt`](xtask/panic-audit-allowlist.txt), which records each function, its number of sites, and why the site is accepted. New, additional or stale sites fail the build.

The BIOS runtime is **not** abort-free. The remaining sites are almost all in the shared drivers (USB/xHCI, HID parsing, heap exhaustion) or are `RefCell` borrow checks that cannot fail, because BIOS calls never re-enter. Indirect calls through trait objects created during initialization are covered by a list of runtime traits in `xtask/src/audit.rs`; a new trait object on the runtime path must be added there.

## Quick Start

### Prerequisites

- Rust nightly toolchain (pinned in `rust-toolchain.toml`)
- GNU `as`, `ld`, `objcopy` and `objdump` (binutils)
- For the QEMU tests: `qemu-system-x86_64`, `cbfstool`, `zstd`, `mkfs.fat` (dosfstools), `mtools`, and `syslinux`

### Build and Test

```bash
# Build the payload, run the abort audit, pack it into the QEMU Q35 coreboot
# ROMs, and run all QEMU scenarios
cargo run --manifest-path xtask/Cargo.toml -- test-qemu

# Run selected scenarios: bios, lfb, syslinux, native
cargo run --manifest-path xtask/Cargo.toml -- test-qemu bios native

# Build the coreboot ROMs only (target/qemu/coreboot-crabios-*.rom)
cargo run --manifest-path xtask/Cargo.toml -- build

# Host unit tests
cargo test -p crabios-core --lib --target x86_64-unknown-linux-gnu
cargo test --manifest-path xtask/Cargo.toml
```

The QEMU scenarios are:

| Scenario | What it boots | What it checks |
| --- | --- | --- |
| `bios` | Real-mode test program (`xtask/src/bios_test.S`) from NVMe, with AHCI and USB disks attached | Every service above, timer ticks, nested BIOS calls from `INT 1Ch` while `INT 16h` blocks, A20, ACPI/SMBIOS anchors, 400 reads per disk (DMA reuse), USB writes |
| `lfb` | Same, with coreboot's linear framebuffer and `-cpu max` (1 GiB-page identity map) | VBE, text rendered on the framebuffer (screenshot) |
| `syslinux` | SYSLINUX from a FAT disk | A real bootloader reaches its prompt and its `TIMEOUT` expires |
| `native` | GPT/FAT disk with a BLS entry and a minimal bzImage | Direct Linux boot, with RSDP and E820 passed to the kernel |

The base coreboot ROMs and how to rebuild them are described in [`firmware/README.md`](firmware/README.md).

## Workspace Structure

| Crate | Description |
| --- | --- |
| `crabios-core` | Platform-agnostic `no_std` x86_64 BIOS library (`PlatformConfig` + `init_platform()`) and embedded 16-bit F-segment shim |
| `crabios-coreboot` | Standalone coreboot ELF payload (`entry32` → long mode; coreboot tables: memory map, framebuffer, serial console, RSDP, SMBIOS, PCIe ECAM via ACPI MCFG) |
| `xtask` | Release build, abort audit, coreboot ROM packaging, and QEMU scenarios |

### Embedding (`PlatformConfig`)

`init_platform()` takes over the CPU's GDT/IDT and never returns. The embedder supplies the memory map, its own image range (reserved in E820), an identity-mapped PML4 below 4 GiB, and optionally a timer, the console (`Console::Uart` for a 16550 UART, `Console::Platform` for its own driver), framebuffer, ECAM regions, block devices, ACPI RSDP, SMBIOS entry point, a `LegacyRegion` implementation (making `0xF0000` writable on chipsets other than Q35/i440FX), and a `ResetHandler`.

### Cargo Features (`crabios-core`)

- `xhci` *(default)*: Enable xHCI USB controller support via `crabefi-drivers`.
- `native-boot` *(default)*: Enable direct Linux kernel boot via `crabefi-boot`.
- `ext4`: Also look for kernels on ext4 partitions (separate `/boot` or a root volume with `/boot`).
- `global-allocator`: Register `crabios-core`'s built-in `#[global_allocator]` (used by standalone payloads; omit when embedding in firmware that provides its own allocator).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT License](LICENSE-MIT) at your option.
