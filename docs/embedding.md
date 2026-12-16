# Embedding

Embedders link `crabios-core`. The other crates exist to run and test it:

| Crate | Contents |
| --- | --- |
| `crabios-core` | The `no_std` BIOS library for i686 and x86-64, with the embedded 16-bit F-segment shim |
| `crabios-coreboot` | A coreboot ELF32 or ELF64 payload. It passes the coreboot memory map, framebuffer, serial console, RSDP, SMBIOS tables, and PCIe ECAM ranges to `crabios-core`. |
| `xtask` | The release build, the abort audit, coreboot ROM packaging, and the QEMU scenarios |

## Initialization stages

Initialization has five stages. The type of the value changes at each stage, so Rust rejects a call in the wrong order.

```text
Platform::new(memory_map, firmware_regions)
    .console(console)
    .plan(Config)
    .install()
    .boot()
```

`console` registers the serial driver and claims the one-shot init slot. `plan` has no side effects. It checks the inputs that decide the memory layout, such as region counts, pool placement, and the PML4 address, and it computes the layout. `install` carries out the plan and takes over the GDT and IDT. Some optional inputs fall back instead of failing at this stage. A missing ECAM range selects legacy PCI config access. A rejected ECAM range turns PCI access off. Display setup drops a framebuffer with invalid parameters. If the 16-bit shim cannot be installed, `install` returns `InstallError::Shim`. The exception is x86-64 with direct Linux boot enabled: crabios logs the error and continues with direct Linux entries only. `boot` finds the boot entries, shows the boot menu if the configuration asks for it, and boots an entry. It never returns.

Each fallible stage returns its own error type. The types are `ConsoleError`, `ConfigError`, and `InstallError`. crabios does not halt on these errors. The embedder decides what to log and when to stop, on the console from the first stage.

## What the embedder supplies

The embedder passes its raw memory map and its own live regions as `PhysRange` values. crabios reserves the live regions in E820 and cleans up the map itself. The embedder also supplies a console, and a `Config` with the following fields:

- framebuffer and ECAM ranges
- block devices
- the ACPI RSDP and the SMBIOS entry point
- `LegacyRegion` control and a `ResetHandler`
- the boot menu policy, `BootMenu::Off` or `BootMenu::Countdown { seconds }` (see [Boot menu](bios-services.md#boot-menu))

Entry requirements differ per architecture. On x86-64 the embedder enters in long mode and supplies the physical address of an identity-mapping PML4 below 4 GiB. On i686 the embedder enters in flat ring-0 protected mode with paging off, interrupts off, and A20 on. The i686 `Config` has no PML4 field.

## Cargo features

These features belong to `crabios-core`:

- `xhci` is on by default. It enables the xHCI USB controller driver from `crabefi-drivers`.
- `native-boot` is on by default and works on x86-64 only. It enables direct Linux boot with `crabefi-boot`.
- `ext4` works on x86-64 only. It adds ext4 to the filesystems searched for kernels, either a separate `/boot` partition or a root volume with a `/boot` directory.
- `global-allocator` registers the built-in `#[global_allocator]`. Standalone payloads use it. Leave it off when the host firmware provides an allocator.
