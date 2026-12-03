# crabios

A minimal legacy x86 BIOS written in Rust, sharing hardware drivers (`crabefi-drivers`) and filesystem/BLS/GRUB/Linux boot code (`crabefi-boot`) with [CrabEFI](https://github.com/ArthurHeymans/CrabEFI).

## Architecture

- **`crabios-core`**: Linkable `no_std` `x86_64` BIOS library (`PlatformConfig` + `init_platform()`), with an embedded 16-bit F-segment (`0xF0000`) real-mode shim and `16↔64` Long Mode interrupt trampoline.
- **`crabios-coreboot`**: Standalone `x86_64` coreboot ELF payload (`entry32` → `64-bit` Long Mode).
- **`xtask`**: Builds with `-C panic=immediate-abort`, audits all BIOS runtime functions for zero panic calls / zero `ud2` traps, injects the payload into `firmware/coreboot-qemu-q35.rom.zst`, and runs an end-to-end QEMU Q35 test with VGA `0xB8000`, `INT 12h`, `INT 15h` E820, NVMe, and AHCI SATA.

## Quick start

```sh
cargo run --manifest-path xtask/Cargo.toml -- test-qemu
```
