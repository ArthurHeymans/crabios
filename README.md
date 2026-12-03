# crabios

A legacy x86 BIOS implementation written in Rust, designed as both a reusable `no_std` library and a standalone coreboot payload.

`crabios` shares its hardware drivers (`crabefi-drivers`), memory map types (`crabefi-memmap`), framebuffer/UI primitives (`crabefi-ui`), and optional direct Linux boot support (`crabefi-boot`) with [CrabEFI](https://github.com/ArthurHeymans/CrabEFI).

## Architecture

Instead of running firmware logic in 16-bit real mode, `crabios` keeps almost the entire BIOS in 64-bit Long Mode Rust code:

- **16-bit F-segment shim (`0xF0000`)**: A small real-mode assembly stub installs the Interrupt Vector Table (IVT) and BIOS Data Area (BDA). Fast, stateless interrupts (`INT 08h`, `INT 11h`, `INT 12h`) are served directly in 16-bit real mode.
- **`16↔64` Long Mode trampoline**: All other software interrupts save guest real-mode registers, switch to 64-bit Long Mode, dispatch into Rust handlers in `crabios-core`, restore registers, and return to the real-mode caller.
- **Panic-free BIOS runtime**: The payload is built with `-C panic=immediate-abort` and `xtask` audits the disassembled BIOS runtime (`crabios_core::bios`, `dispatch`, `bregs`) to verify zero panic calls and zero `ud2` traps.

## Supported Services

| Interrupt | Description |
| --- | --- |
| `INT 08h` | PIT timer tick counter (BDA `0x046C`, handled in 16-bit real mode) |
| `INT 10h` | Video services: legacy VGA text mode (`0xB8000`), linear framebuffer text console, and VESA VBE 2.0 (`AX=4F00h..4F02h`) |
| `INT 11h` | Equipment list (handled in 16-bit real mode) |
| `INT 12h` | Conventional memory size in KiB (handled in 16-bit real mode) |
| `INT 13h` | Disk services: CHS and LBA extended read/write (`AH=02h/03h/42h/43h`), drive parameters (`AH=08h/48h`), backed by `crabefi-drivers` (NVMe, AHCI/SATA, SDHCI, USB mass storage) |
| `INT 15h` | System memory map (`AX=E820h`), extended memory size (`AX=E801h`, `AH=88h`) |
| `INT 16h` | Keyboard input (PS/2, USB HID, serial console) |
| `INT 19h` | Bootstrap loader (MBR sector 0 load and execution at `0x0000:0x7C00`) |
| `INT 1Ah` | Real-time clock / BDA tick counter and PCI BIOS checks |

When the `native-boot` feature is enabled (default), `crabios-core` can also load and boot Linux kernels directly using `crabefi-boot` (FAT/ext4/ISO9660, GPT, BLS, and GRUB config parsing).

## Quick Start

### Prerequisites

- Rust nightly toolchain (pinned in `rust-toolchain.toml`)
- `qemu-system-x86_64`, `cbfstool`, `zstd`, and `objdump` (for building the coreboot ROM and running QEMU tests)

### Build and Test

```bash
# Build the coreboot payload, run the panic-free disassembly audit,
# pack it into a QEMU Q35 coreboot ROM, and run the end-to-end QEMU test
cargo run --manifest-path xtask/Cargo.toml -- test-qemu

# Build the coreboot ROM only
cargo run --manifest-path xtask/Cargo.toml -- build

# Run host unit tests
cargo test -p crabios-core --lib --target x86_64-unknown-linux-gnu
```

## Workspace Structure

| Crate | Description |
| --- | --- |
| `crabios-core` | Platform-agnostic `no_std` x86_64 BIOS library (`PlatformConfig` + `init_platform()`) and embedded 16-bit F-segment shim |
| `crabios-coreboot` | Standalone coreboot ELF payload (`entry32` → 64-bit Long Mode, coreboot table & CBMEM parsing) |
| `xtask` | Build, panic-free disassembly audit, coreboot ROM packaging, and QEMU Q35 integration test runner |

### Cargo Features (`crabios-core`)

- `xhci` *(default)*: Enable xHCI USB controller support via `crabefi-drivers`.
- `native-boot` *(default)*: Enable direct Linux kernel boot via `crabefi-boot`.
- `ext4`: Enable ext4 filesystem support in `crabefi-boot`.
- `global-allocator`: Register `crabios-core`'s built-in `#[global_allocator]` (used by standalone payloads; omit when embedding in firmware that provides its own allocator).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT License](LICENSE-MIT) at your option.
