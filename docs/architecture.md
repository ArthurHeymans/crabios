# Architecture

crabios has two builds. The default build is 64-bit Rust in long mode. The `i686` build is 32-bit Rust in protected mode, for Pentium Pro and newer CPUs. The i686 build has no long mode, MMX, or SSE code. Both builds provide the same 16-bit real-mode BIOS interface.

## Shim and trampoline

The interrupt vector table points at a small assembly shim in the F-segment at `0xF0000`. The shim handles the timer tick, `INT 11h`, `INT 12h`, and PIC acknowledgement for unused IRQs in real mode. Every other service goes through a trampoline. The trampoline saves a register frame on the caller's stack, switches to 32-bit or 64-bit mode, and calls a Rust dispatcher. The dispatcher works on an aligned copy of the extended BIOS data area. The trampoline then returns with the caller's full stack pointer and A20 state. Real-mode copies handle 64 KiB stack wraparound.

Each call has its own frame, so a BIOS call from an interrupt handler is safe. One example is a call from a hooked `INT 1Ch` handler. A blocking service such as `INT 16h AH=00h` returns to real mode, enables interrupts for a short time so the timer keeps running, and retries.

Each build installs its own GDT and IDT. The IDT logs a CPU exception instead of resetting the machine. A Rust abort compiles to `ud2`, so an abort is logged the same way. See [Development](development.md) for the build-time audit that tracks abort sites.

## Platform setup

At startup crabios sets up the legacy platform. It remaps the 8259 PICs to the real-mode vectors at `08h` and `70h`. It runs the PIT at 18.2 Hz. It puts the local APIC in virtual-wire mode. It copies the ACPI RSDP and the SMBIOS entry point into the F-segment, where legacy-booted operating systems look for them.

The shim masks chipset NMI at port `0x70` during a mode switch. It restores the previous state if the chipset lets it read the state back. On a write-only chipset it enables legacy NMI after the switch. crabios keeps LAPIC LINT1 masked while it owns the IDT. Embedders must keep other NMI sources off until the operating system sets them up.

## Memory

The BIOS heap and DMA pages come from a 16 MiB pool below 4 GiB. The pool is reserved in the E820 map. A bitmap tracks the DMA pages, so xHCI can reuse a page from one transfer to the next. The E820 map crabios reports is sorted and has no overlapping entries.
