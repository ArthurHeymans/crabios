# Development

## Prerequisites

You need the following tools:

- the Rust nightly toolchain pinned in `rust-toolchain.toml`
- GNU `as`, `ld`, `objcopy`, and `objdump` from binutils
- `qemu-system-x86_64`, `cbfstool`, `zstd`, `mkfs.fat` from dosfstools, `mtools`, and `syslinux`, for the QEMU tests

## Verification

Run `cargo xtask` from the repository root. CI runs four verification tiers. `verify fast` runs format checks, Clippy, and unit tests. `verify qemu` runs the abort audit and all QEMU scenarios on both architectures. `verify miri` runs the host tests under Miri. `verify full` runs all three.

```bash
cargo xtask verify fast
cargo xtask verify qemu
cargo xtask verify full
```

Other useful commands:

```bash
# Build, audit, and run all QEMU scenarios.
cargo xtask test-qemu

# Run two scenarios only. The choices are bios, lfb, syslinux, native, menu, and menu-fallback.
cargo xtask test-qemu bios native

# Build the x86-64 coreboot ROMs in target/qemu/.
cargo xtask build

# Record the README animation (needs ImageMagick).
cargo xtask demo-gif

# Build the i686 ROMs, test them, and lint the i686 build.
cargo xtask build --arch i686
cargo xtask test-qemu --arch i686
cargo xtask clippy --arch i686
```

## QEMU scenarios

| Scenario | What it boots | What it checks |
| --- | --- | --- |
| `bios` | A real-mode test program from NVMe, with AHCI and USB disks attached | Every service in [BIOS services](bios-services.md), full and wrapped stacks, timer ticks, a PS/2 key pressed with QEMU `sendkey` that must raise `INT 09h` and reach `INT 16h`, nested BIOS calls during a blocking `INT 16h`, A20, ACPI and SMBIOS tables, 400 reads per disk, and USB writes |
| `lfb` | The same test program, with the coreboot linear framebuffer | VBE calls and text on the framebuffer, checked with a screenshot |
| `syslinux` | SYSLINUX from a FAT disk | SYSLINUX reaches its prompt and its timeout expires. Then a label typed on the PS/2 keyboard with QEMU `sendkey` reaches SYSLINUX through `INT 16h`. |
| `native` | A GPT disk with a FAT partition, a BLS entry, and a small bzImage. x86-64 only. | Direct Linux boot. The kernel receives the RSDP and the E820 map. The GPT protective MBR has no boot code, so the Linux entry is the only one and no menu appears. |
| `menu` | x86-64: a disk with a broken and a working BLS entry on NVMe, and a SYSLINUX disk on SATA. i686: two SYSLINUX disks. | The boot menu lists the entries and counts down, on the coreboot linear framebuffer, checked with a screenshot before the first key. On x86-64 the user picks the broken entry with `1` on the PS/2 keyboard, gets the menu back with the error, then picks SYSLINUX with End and Enter. On i686 the countdown boots the first disk. |
| `menu-fallback` | The x86-64 disk with a broken and a working BLS entry | Nobody presses a key. The countdown boots the broken entry, falls through, and boots the working kernel. |
| `highmem` | The BIOS test program with 5 GiB of RAM. i686 only. | E820 reports RAM above 4 GiB. `INT 13h` rejects a flat transfer above 4 GiB or across that boundary. |

[`firmware/README.md`](../firmware/README.md) describes the base coreboot ROMs and how to rebuild them.

`cargo xtask demo-gif` records the README animation, `docs/images/boot-menu.gif`, and needs ImageMagick. It boots the text-mode ROM with the `native` disk on NVMe and a SYSLINUX disk on SATA. It waits for the menu, lets the countdown run for about a second and a half, presses Down and Enter with QEMU `sendkey`, and stops at the SYSLINUX prompt. QEMU screendumps are taken every 100 ms from crabios's first log line on. Identical consecutive screendumps become one frame that stays up for as long as the screen did not change. The blank screen while crabios looks for boot entries is cut to 0.6 seconds, and the last frame stays up for 3 seconds before the loop restarts.

## Abort audit

The release payload builds with `-C panic=immediate-abort`. A panic becomes a `ud2` instruction, and the IDT reports it. At build time `xtask` checks the release image for abort sites. It walks the call graph from the BIOS dispatcher and follows linker relocations to find calls through data pointers. It compares each abort site against [`xtask/panic-audit-allowlist.txt`](../xtask/panic-audit-allowlist.txt). The allowlist names the function, counts its sites, and says why each site is acceptable. A new, extra, or stale site fails the build.

The BIOS runtime still has abort sites. Most are in the shared USB and xHCI drivers, in HID parsing, or on heap exhaustion. The rest are `RefCell` borrow checks. Those checks cannot fail because a BIOS call never re-enters the dispatcher. Calls through trait objects and boxed async tasks do not appear in a plain call graph, so [`xtask/src/audit.rs`](../xtask/src/audit.rs) lists those targets by hand. Add a new runtime target there. The audit catches unreviewed abort sites. It does not prove that a site is reachable or unreachable.
