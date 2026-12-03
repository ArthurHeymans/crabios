//! Direct 64-bit Linux `bzImage` boot protocol (optional `native-boot` feature).
//!
//! Bypasses MBR/GRUB when `PlatformConfig::direct_linux` is supplied:
//! 1. Parses the Linux x86 boot header (`HdrS` magic at offset `0x202`).
//! 2. Copies the protected-mode kernel payload to `code32_start` (default `0x100000`).
//! 3. Copies the command line to `0x4B000` and optional initrd to `0x0100_0000` (16 MiB).
//! 4. Populates the Linux zero-page (`boot_params` at `0x90000`) with `crabios`'s
//!    E820 map and optional linear framebuffer `screen_info` (`VIDEO_TYPE_VLFB`).
//! 5. Jumps to 64-bit Linux entry (`code32_start + 0x200`) with `RSI = boot_params`.

use crabefi_ui::FramebufferConfig;
use zerocopy::IntoBytes;

use crate::bios::e820;
use crate::platform::DirectLinuxConfig;

const BOOT_PARAMS_ADDR: u64 = 0x0009_0000;
const CMDLINE_ADDR: u64 = 0x0004_B000;
const DEFAULT_KERNEL_LOAD_ADDR: u64 = 0x0010_0000;
const DEFAULT_INITRD_LOAD_ADDR: u64 = 0x0100_0000;
const LINUX_HDR_MAGIC: [u8; 4] = *b"HdrS";

#[derive(Debug, Clone, Copy)]
pub enum LinuxBootError {
    ImageTooSmall,
    BadMagic,
    UnsupportedProtocol(u16),
    TruncatedPayload,
}

/// Boot a Linux x86_64 `bzImage` directly in 64-bit Long Mode.
pub fn boot_bzimage(
    cfg: &DirectLinuxConfig<'_>,
    framebuffer: Option<FramebufferConfig>,
) -> Result<!, LinuxBootError> {
    let img = cfg.kernel;
    if img.len() < 0x260 {
        return Err(LinuxBootError::ImageTooSmall);
    }
    if img[0x202..0x206] != LINUX_HDR_MAGIC {
        return Err(LinuxBootError::BadMagic);
    }
    let version = u16::from_le_bytes([img[0x206], img[0x207]]);
    if version < 0x020C {
        return Err(LinuxBootError::UnsupportedProtocol(version));
    }

    let setup_sects = match img[0x1F1] {
        0 => 4usize,
        n => n as usize,
    };
    let payload_off = (setup_sects + 1) * 512;
    if payload_off >= img.len() {
        return Err(LinuxBootError::TruncatedPayload);
    }
    let kernel_payload = &img[payload_off..];

    let code32_start = u32::from_le_bytes([img[0x214], img[0x215], img[0x216], img[0x217]]) as u64;
    let load_addr = if code32_start >= 0x10_0000 {
        code32_start
    } else {
        DEFAULT_KERNEL_LOAD_ADDR
    };

    log::info!(
        "Direct Linux boot: bzImage proto {:#06x}, loading {} bytes to {:#x}",
        version,
        kernel_payload.len(),
        load_addr
    );

    // SAFETY: Identity-mapped low/extended RAM allocated for Linux zero-page,
    // cmdline, kernel payload, and optional initrd.
    unsafe {
        // 1. Zero 4 KiB boot_params and copy setup header (0x1F1..0x290).
        let bp = BOOT_PARAMS_ADDR as *mut u8;
        core::ptr::write_bytes(bp, 0, 4096);
        let hdr_end = img.len().min(0x290);
        core::ptr::copy_nonoverlapping(img.as_ptr().add(0x1F1), bp.add(0x1F1), hdr_end - 0x1F1);

        // 2. Copy protected-mode kernel payload.
        core::ptr::copy_nonoverlapping(
            kernel_payload.as_ptr(),
            load_addr as *mut u8,
            kernel_payload.len(),
        );

        // 3. Copy NUL-terminated command line.
        let cmd_bytes = cfg.cmdline.as_bytes();
        let cmd_len = cmd_bytes.len().min(2047);
        core::ptr::copy_nonoverlapping(cmd_bytes.as_ptr(), CMDLINE_ADDR as *mut u8, cmd_len);
        core::ptr::write_volatile((CMDLINE_ADDR + cmd_len as u64) as *mut u8, 0);

        // type_of_loader = 0xFF (undefined / custom bootloader)
        *bp.add(0x210) = 0xFF;
        // cmd_line_ptr (offset 0x228)
        core::ptr::write_unaligned(bp.add(0x228) as *mut u32, CMDLINE_ADDR as u32);
        // code32_start (offset 0x214)
        core::ptr::write_unaligned(bp.add(0x214) as *mut u32, load_addr as u32);

        // 4. Optional initrd.
        if let Some(initrd) = cfg.initrd {
            core::ptr::copy_nonoverlapping(
                initrd.as_ptr(),
                DEFAULT_INITRD_LOAD_ADDR as *mut u8,
                initrd.len(),
            );
            // ramdisk_image (0x218) and ramdisk_size (0x21C)
            core::ptr::write_unaligned(bp.add(0x218) as *mut u32, DEFAULT_INITRD_LOAD_ADDR as u32);
            core::ptr::write_unaligned(bp.add(0x21C) as *mut u32, initrd.len() as u32);
        }

        // 5. Populate E820 table in boot_params (count at 0x1E8, entries at 0x2D0).
        let mut count = 0u8;
        let mut idx = 0usize;
        while count < 128 {
            let Some((entry, next)) = e820::get(idx) else {
                break;
            };
            let bytes = entry.as_bytes();
            core::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                bp.add(0x2D0 + (count as usize) * 20),
                20,
            );
            count += 1;
            if next == 0 {
                break;
            }
            idx = next;
        }
        *bp.add(0x1E8) = count;

        // 6. Populate screen_info (offset 0x000) if a linear framebuffer is present.
        if let Some(fb) = framebuffer {
            // orig_video_isVGA (0x0F) = 0x23 (VIDEO_TYPE_VLFB)
            *bp.add(0x0F) = 0x23;
            // lfb_width (0x12), lfb_height (0x14), lfb_depth (0x16)
            core::ptr::write_unaligned(bp.add(0x12) as *mut u16, fb.width as u16);
            core::ptr::write_unaligned(bp.add(0x14) as *mut u16, fb.height as u16);
            core::ptr::write_unaligned(bp.add(0x16) as *mut u16, fb.bits_per_pixel as u16);
            // lfb_base (0x18), lfb_size (0x1C in 64 KiB units), lfb_linelength (0x24)
            core::ptr::write_unaligned(bp.add(0x18) as *mut u32, fb.physical_address as u32);
            core::ptr::write_unaligned(
                bp.add(0x1C) as *mut u32,
                (fb.size() / 65536).max(1) as u32,
            );
            core::ptr::write_unaligned(bp.add(0x24) as *mut u16, fb.bytes_per_line() as u16);
            // color masks: red_size (0x26), red_pos (0x27), green_size (0x28), green_pos (0x29),
            // blue_size (0x2A), blue_pos (0x2B)
            *bp.add(0x26) = fb.red_mask_size;
            *bp.add(0x27) = fb.red_mask_pos;
            *bp.add(0x28) = fb.green_mask_size;
            *bp.add(0x29) = fb.green_mask_pos;
            *bp.add(0x2A) = fb.blue_mask_size;
            *bp.add(0x2B) = fb.blue_mask_pos;
            // capabilities (0x36) = VIDEO_CAPABILITY_64BIT_BASE if >4G
            if fb.physical_address > u32::MAX as u64 {
                core::ptr::write_unaligned(bp.add(0x36) as *mut u32, 0x02);
                core::ptr::write_unaligned(
                    bp.add(0x3A) as *mut u32,
                    (fb.physical_address >> 32) as u32,
                );
            }
        }

        // 7. Quiesce firmware DMA and jump to 64-bit Linux startup_64 (load_addr + 0x200).
        crabefi_drivers::drivers::pci::shutdown_drivers();
        crabefi_drivers::drivers::pci::disable_all_bus_mastering_for_handoff();

        let entry64 = load_addr + 0x200;
        core::arch::asm!(
            "cli",
            "jmp {entry}",
            entry = in(reg) entry64,
            in("rsi") BOOT_PARAMS_ADDR,
            options(noreturn)
        );
    }
}
