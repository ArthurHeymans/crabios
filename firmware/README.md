# Base coreboot ROMs for QEMU tests

`xtask` injects the crabios payload into these payload-less coreboot images
(`cbfstool add-payload`) and boots them in QEMU.

| File | Board | Graphics | Defconfig |
| --- | --- | --- | --- |
| `coreboot-qemu-q35.rom.zst` | QEMU q35 / ICH9 | VGA text mode | `coreboot-qemu-q35.defconfig` |
| `coreboot-qemu-q35-lfb.rom.zst` | QEMU q35 / ICH9 | Linear framebuffer (bochs) | `coreboot-qemu-q35-lfb.defconfig` |

## Provenance

- Source: upstream coreboot tag `26.09`
  (`8b0e34f90e08547cf19e550a43ed72f69c39d6ed`), clean tree; `build_info` in CBFS
  reports `COREBOOT_VERSION: 26.09`.
- Toolchain: `nixpkgs#coreboot-toolchain.i386` (coreboot toolchain
  `v2026-09-24_8b0e34f9`, GCC 15.2.0, IASL 20251212).
- Uncompressed SHA-256:
  - `coreboot-qemu-q35.rom`: `fce3b0db662046b8fb541eda0bb4b9a47459ab27f2224854534a4e3ee4c27edc`
  - `coreboot-qemu-q35-lfb.rom`: `56b24c136b154eac92aa00ac7a9e41ea5b1f7c63599942265f0238969f6f3990`

Each image also carries its full `config` and `build_info` in CBFS:

```bash
zstd -d coreboot-qemu-q35.rom.zst -o /tmp/q35.rom
cbfstool /tmp/q35.rom extract -n config -f /tmp/q35.config -m x86
```

## Rebuilding

```bash
firmware/build-coreboot.sh "$(nix build nixpkgs#coreboot-toolchain.i386 --no-link --print-out-paths)/bin/"
```

Without an argument the script builds the coreboot toolchain first.
