# crabios

A legacy x86 BIOS implementation written in Rust, designed as both a reusable `no_std` library and a standalone coreboot payload.

`crabios` shares its hardware drivers (`crabefi-drivers`), memory map types (`crabefi-memmap`), framebuffer primitives (`crabefi-ui`), and optional direct Linux boot support (`crabefi-boot`) with [CrabEFI](https://github.com/ArthurHeymans/CrabEFI).

## Architecture

Crabios is built as either **64-bit long-mode Rust** (the default) or **32-bit protected-mode Rust** (`i686`). Both builds expose the same 16-bit real-mode BIOS interface. The i686 build targets Pentium Pro or newer and does not use long mode, MMX, or SSE. QEMU tests use the Pentium III model with MMX and SSE disabled.

- **16-bit F-segment shim (`0xF0000`)**: A small real-mode assembly stub that the IVT points at. The timer tick (`INT 08h`), `INT 11h`, `INT 12h` and PIC acknowledgement for unused IRQs run directly in real mode.
- **`16↔32` or `16↔64` trampoline**: Every other service saves a register frame on the *caller's* stack, switches modes, calls the shared Rust dispatcher with an aligned EBDA copy, and returns with the caller's full stack pointer. The real-mode copies honor 64 KiB stack wraparound. Because each call has its own frame, BIOS calls from interrupt handlers (e.g. a hooked `INT 1Ch`) are safe. Blocking services such as `INT 16h AH=00h` return to real mode, briefly enable interrupts so the timer keeps ticking, and retry. The caller's A20 state is preserved.
- **Exceptions are reported, not fatal resets**: Each build installs its own GDT and mode-appropriate IDT. A CPU exception (including a Rust abort, which compiles to `ud2`) is logged instead of silently resetting the machine.
- **Legacy platform state**: the 8259 PICs are remapped to the real-mode vectors (`08h`/`70h`), the PIT runs at 18.2 Hz, the local APIC is put in virtual-wire mode, and the ACPI RSDP and SMBIOS entry points are copied into the F-segment, where legacy-booted operating systems look for them.
- **NMI routing**: The shim masks chipset NMI at port `0x70` during mode changes. It restores the prior state on systems with readback, and defaults to enabling legacy NMI afterward on write-only implementations. Crabios leaves LAPIC LINT1 masked while it owns the IDT; embedders must leave other NMI sources disabled until the OS configures them.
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

The i686 runtime can only access physical addresses below 4 GiB. E820 can still describe higher memory, but INT 13h rejects flat buffers outside the 32-bit address space, and device MMIO must be reachable below 4 GiB.

On x86-64, when the `native-boot` feature is enabled (default), `crabios-core` first looks for Linux kernels on GPT or MBR partitions (FAT, plus ext4 with the `ext4` feature) via BLS entries or `grub.cfg`, and boots them directly with `crabefi-boot`. The i686 build boots through the legacy MBR path instead.

## Abort audit

The release payload is built with `-C panic=immediate-abort`, so a panic is a `ud2` that the IDT reports. `xtask` audits the release image: it walks the call graph from the BIOS dispatcher, follows linker relocations for data pointers, and checks each abort site it finds against [`xtask/panic-audit-allowlist.txt`](xtask/panic-audit-allowlist.txt), which records each function, its number of sites, and why the site is accepted (with optional `[x86_64]` / `[i686]` tags for architecture-specific entries). New, additional or stale sites fail the build.

The BIOS runtime is **not** abort-free. The remaining sites are almost all in the shared drivers (USB/xHCI, HID parsing, heap exhaustion) or are `RefCell` borrow checks that cannot fail, because BIOS calls never re-enter. Indirect calls through trait objects and boxed async tasks created during initialization are modeled explicitly in [`xtask/src/audit.rs`](xtask/src/audit.rs). Add new runtime targets there; the audit is a check, not a proof of reachability.

## Quick Start

### Prerequisites

- Rust nightly toolchain (pinned in `rust-toolchain.toml`)
- GNU `as`, `ld`, `objcopy` and `objdump` (binutils)
- For the QEMU tests: `qemu-system-x86_64`, `cbfstool`, `zstd`, `mkfs.fat` (dosfstools), `mtools`, and `syslinux`

### Build and Test

Run `cargo xtask` commands from the repository root. The verification tiers
CI runs are `verify fast` (fmt, clippy, unit tests), `verify qemu` (abort
audit + all QEMU scenarios on both architectures), `verify miri` (host tests
under Miri), and `verify full` (fast + qemu + miri):

```bash
cargo xtask verify fast
cargo xtask verify qemu
cargo xtask verify full
```

```bash
# Build the payload, run the abort audit, pack it into the QEMU Q35 coreboot
# ROMs, and run all QEMU scenarios
cargo xtask test-qemu

# Run selected scenarios: bios, lfb, syslinux, native
cargo xtask test-qemu bios native

# Build the x86-64 ROMs only (target/qemu/coreboot-crabios-*.rom)
cargo xtask build

# Build i686 ROMs (target/qemu/i686/coreboot-crabios-*.rom)
cargo xtask build --arch i686

# Run all i686 scenarios without long mode, and lint the i686 build
cargo xtask test-qemu --arch i686
cargo xtask clippy --arch i686
```

The QEMU scenarios are:

| Scenario | What it boots | What it checks |
| --- | --- | --- |
| `bios` | Real-mode test program (`xtask/src/bios_test.S`) from NVMe, with AHCI and USB disks attached | Every service above, full `ESP` and wrapped stacks, timer ticks, nested BIOS calls while `INT 16h` blocks, A20, ACPI/SMBIOS, 400 reads per disk, USB writes |
| `lfb` | Same, with coreboot's linear framebuffer (`-cpu max` for the x86-64 build) | VBE, text rendered on the framebuffer (screenshot) |
| `syslinux` | SYSLINUX from a FAT disk | A real bootloader reaches its prompt and its `TIMEOUT` expires |
| `native` (x86-64) | GPT/FAT disk with a BLS entry and a minimal bzImage | Direct Linux boot, with RSDP and E820 passed to the kernel |
| `highmem` (i686) | BIOS test with 5 GiB RAM | E820 reports RAM above 4 GiB; INT 13h rejects flat transfers above or across 4 GiB |

The base coreboot ROMs and how to rebuild them are described in [`firmware/README.md`](firmware/README.md).

## Workspace Structure

| Crate | Description |
| --- | --- |
| `crabios-core` | `no_std` BIOS library for i686 and x86-64 (staged `Platform` initialization) and embedded 16-bit F-segment shim |
| `crabios-coreboot` | Standalone coreboot ELF32 or ELF64 payload; passes the coreboot memory map, framebuffer, serial console, RSDP, SMBIOS, and PCIe ECAM to the BIOS |
| `xtask` | Release build, abort audit, coreboot ROM packaging, and QEMU scenarios |

### Embedding

Initialization is staged and typestate-checked: `Platform::new(memory_map, firmware_regions)` → `console(console)` → `plan(Config)` → `install()` → `boot()`. The console stage registers the serial driver first (and claims the one-shot init slot); `plan` is pure — it validates the inputs that determine the memory layout (region counts, pool placement, PML4) and computes it before anything irreversible happens; `install` executes the plan and takes over the CPU's GDT/IDT (a few optional inputs deliberately degrade there instead: missing ECAM regions select legacy PCI access, rejected explicit ECAM disables PCI access, and display init filters invalid framebuffer parameters). Each fallible stage returns a typed error (`ConsoleError`/`ConfigError`/`InstallError`; crabios never halts on the embedder's behalf — logging and stopping is the embedder's policy, on the console registered in stage one), and `boot()` never returns. The embedder supplies its raw memory map and its own live regions as `PhysRange`s (reserved in E820; crabios sanitizes the map itself), a console to `console()`, and framebuffer, ECAM regions, block devices, ACPI RSDP, SMBIOS entry point, `LegacyRegion` control, and a `ResetHandler` in `Config`. On x86-64, enter in long mode and supply the physical address of the identity-mapping PML4 below 4 GiB; on i686, enter in flat ring-0 protected mode with paging disabled, interrupts disabled, and A20 enabled — there is no PML4 field.

### Cargo Features (`crabios-core`)

- `xhci` *(default)*: Enable xHCI USB controller support via `crabefi-drivers`.
- `native-boot` *(default, x86-64 only)*: Enable direct Linux kernel boot via `crabefi-boot`.
- `ext4` *(x86-64 only)*: Also look for kernels on ext4 partitions (separate `/boot` or a root volume with `/boot`).
- `global-allocator`: Register `crabios-core`'s built-in `#[global_allocator]` (used by standalone payloads; omit when embedding in firmware that provides its own allocator).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT License](LICENSE-MIT) at your option.
