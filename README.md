# crabios

crabios is a legacy x86 BIOS written in Rust. It ships as a `no_std` library, `crabios-core`, that host firmware links in, and as a standalone coreboot payload, `crabios-coreboot`. The Rust code runs in 64-bit long mode or 32-bit protected mode and provides a 16-bit real-mode BIOS interface through a small assembly shim. crabios shares its hardware drivers, memory map and framebuffer types, and Linux boot code with [CrabEFI](https://github.com/ArthurHeymans/CrabEFI).

![Animation of the crabios boot menu in QEMU. It lists a direct Linux entry and SYSLINUX and counts down from 3. Down moves the highlight to SYSLINUX and stops the countdown, Enter boots it, and SYSLINUX shows its banner and boot prompt.](docs/images/boot-menu.gif)

The crabios boot menu in QEMU, recorded with `cargo xtask demo-gif`. It lists a kernel that crabios can boot directly and a SYSLINUX disk. Down and Enter pick SYSLINUX, which then loads through `INT 13h` and prints through `INT 10h`.

## What it provides

crabios provides the BIOS services a legacy bootloader needs. It has an 80x25 text console with VESA VBE, disks over NVMe, AHCI, SDHCI and USB mass storage, keyboard input from PS/2, USB HID and the serial console, the E820 memory map, PCI BIOS, and MBR boot. On x86-64 it can also boot a Linux kernel directly from a BLS entry or `grub.cfg`, without a legacy bootloader. A boot menu on the screen and the serial console lists every entry it finds. [BIOS services](docs/bios-services.md) lists every interrupt and function.

## Try it

You need the Rust nightly toolchain pinned in `rust-toolchain.toml`, GNU binutils, and QEMU with its test tools. [Development](docs/development.md) lists the full set.

```bash
# Format checks, Clippy, and unit tests
cargo xtask verify fast

# Build the payload and run the QEMU scenarios on both architectures
cargo xtask test-qemu

# Build the x86-64 coreboot ROMs in target/qemu/
cargo xtask build
```

## Documentation

- [Architecture](docs/architecture.md) explains the two builds, the F-segment shim and mode-switch trampoline, platform setup, and memory.
- [BIOS services](docs/bios-services.md) lists the supported interrupts and functions, the i686 address limit, and direct Linux boot.
- [Embedding](docs/embedding.md) covers the staged initialization API, what the host firmware supplies, entry requirements, and Cargo features.
- [Development](docs/development.md) covers prerequisites, the verification tiers, the QEMU scenarios, and the abort audit.
- [Base coreboot ROMs](firmware/README.md) records where the QEMU test ROMs came from and how to rebuild them.

## Crates

- `crabios-core` is the `no_std` BIOS library for i686 and x86-64.
- `crabios-coreboot` is the coreboot payload that hands coreboot tables to `crabios-core`.
- `xtask` builds the release payload, runs the abort audit, packs coreboot ROMs, and runs the QEMU scenarios.

## License

crabios is licensed under either the [Apache License, Version 2.0](LICENSE-APACHE) or the [MIT License](LICENSE-MIT), at your option.
