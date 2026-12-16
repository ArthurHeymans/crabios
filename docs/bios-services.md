# BIOS services

| Interrupt | Service |
| --- | --- |
| `INT 08h` | PIT tick. Updates the counter at BDA `0x046C`, handles midnight rollover, and chains to `INT 1Ch`. Runs in real mode. |
| `INT 09h` | Keyboard IRQ. Moves keys from the PS/2 keyboard, USB HID keyboards, and the serial console into the BDA keyboard buffer. |
| `INT 10h` | 80x25 text console on VGA text memory and on the linear framebuffer, with a CP437 font. On the framebuffer the grid is centred and scaled by the largest whole factor that fits. Supports `AH=00h` for text modes, `01h` to `03h`, window scrolling at `05h` to `0Ah`, `0Eh`, `0Fh`, `12h BL=10h`, `13h` in all write modes, `1Ah`, and VESA VBE 2.0 at `AX=4F00h` to `4F03h`. Text output also goes to the serial console. |
| `INT 11h` | Equipment list. Runs in real mode. |
| `INT 12h` | Conventional memory size, 639 KiB. Runs in real mode. |
| `INT 13h` | Disks from `crabefi-drivers` with 512-byte sectors. The drivers cover NVMe, AHCI and SATA, SDHCI, and USB mass storage. Supports `AH=00h` to `04h`, `08h`, `0Ch`, `0Dh`, `10h`, `11h`, `15h`, and EDD 1.1 at `41h` to `44h`, `47h`, and `48h`. EDD includes 64-bit flat DAP buffers. |
| `INT 15h` | Memory size and map at `AX=E820h`, `AX=E801h`, and `AH=88h`. A20 gate control at `AX=2400h` to `2403h`. |
| `INT 16h` | Keyboard input from the BDA buffer at `AH=00h` to `03h`, `05h`, `09h`, and `10h` to `12h`. Input comes from PS/2, USB HID, and the serial console. The serial path decodes ANSI cursor and function keys. |
| `INT 19h` | Boot. Loads sector 0 of the first drive that has the boot signature and boot code to `0000:7C00`. A GPT protective MBR with an empty code area does not count. If no drive boots, crabios waits for a key or for 60 seconds, then calls the platform reset handler. It halts if the platform has no reset handler. |
| `INT 1Ah` | Tick counter at `AH=00h` and `01h`. RTC time and date at `AH=02h` to `05h`. PCI BIOS at `AX=B101h` to `B103h` and `B108h` to `B10Dh`. |

## Limits

The i686 build can only reach physical addresses below 4 GiB. E820 can still report memory above 4 GiB. `INT 13h` rejects flat buffers outside the 32-bit address space. Device MMIO must sit below 4 GiB.

## Boot entries

After the services are installed, `Installed::boot` collects the boot entries. Each BIOS drive whose sector 0 has the boot signature and boot code is an MBR entry. crabios names the entry after the boot loader when sector 0 carries its name: GRUB, SYSLINUX, EXTLINUX, or ISOLINUX.

On x86-64 the default `native-boot` feature adds direct Linux entries ahead of the MBR entries. crabios looks for kernels on GPT and MBR partitions. It reads FAT, and ext4 with the `ext4` feature. It takes entries from BLS and from `grub.cfg`, and keeps an entry only if its kernel and every initrd exist. It boots a chosen kernel directly with `crabefi-boot`. The i686 build has MBR entries only.

## Boot menu

`Config::boot_menu` decides how an entry is chosen. With `BootMenu::Off`, crabios boots the first entry that starts and tries the next if one fails to load. With `BootMenu::Countdown`, crabios shows a menu when there is more than one entry. A single entry boots at once. The coreboot payload uses a 3 second countdown.

The menu lists each entry with its title, its source (`BLS`, `GRUB`, or `MBR`), and its disk. When the countdown runs out, crabios boots the highlighted entry, then the others in order, as without a menu, and resets if none starts. Up, Down, Home, End, Enter, and `1` to `9` stop the countdown. Other keys do not, so stray bytes from a serial console cannot stop an unattended boot. Enter boots the highlighted entry, and `1` to `9` boot that entry. If the entry the user chose fails to load, the menu comes back with the error and counts down again on the next entry. Keys pressed before the menu appears, and keys still pending when it closes, are discarded.

crabios draws the menu itself on the text screen, so it shows on VGA text memory and on the linear framebuffer. It also draws the menu on the serial console as a full-screen ANSI terminal with line wrap off, sending only the cells that change, and reads keys from the PS/2 keyboard, USB HID keyboards, and the serial console. While the menu is up, crabios turns logging off so log lines cannot scroll the serial terminal.
