# crabios agent notes

Verification lives in `xtask` — do not inline cargo commands CI doesn't run.

| Change touches | Run from repo root |
| --- | --- |
| anything | `cargo xtask verify fast` (fmt, clippy on x86_64/i686 + `ext4` feature + host tests, unit tests) |
| unsafe code | `cargo xtask verify miri` (host-testable unsafe/parsers only; asm, port I/O and physical-memory paths are not reachable there — QEMU covers those; slow) |
| BIOS services, shim, display, boot path, release/audit | `cargo xtask verify qemu` (abort audit + all QEMU scenarios, both architectures) |
| everything, before submitting | `cargo xtask verify full` |

- Single scenarios while iterating: `cargo xtask test-qemu [bios|lfb|syslinux|native] [--arch i686]`.
- The pinned toolchain is nightly (`rust-toolchain.toml`); `cargo xtask` needs GNU `as`/`ld`/`objcopy`/`objdump`.
- No fake hardware mocks: pure logic gets host unit tests, firmware behaviour gets QEMU scenarios.
- Prefer typestates/enums over boolean lifecycle flags; illegal states should be unrepresentable.
