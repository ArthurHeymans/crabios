//! Test disk images for the QEMU scenarios.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::run;

pub const SECTOR: usize = 512;
/// LBA of the magic line printed by the stage 2 drive test.
const MAGIC_LBA: usize = 64;
/// Stage 2 occupies LBA 1..=59 (loaded to 0x0600..0x7C00 by the MBR).
const STAGE2_MAX: usize = 59 * SECTOR;

/// Assemble a 16-bit test program linked at `base` into a flat binary.
fn assemble16(src: &Path, base: u32, out_dir: &Path, name: &str, defines: &[&str]) -> Vec<u8> {
    let obj = out_dir.join(format!("{name}.o"));
    let elf = out_dir.join(format!("{name}.elf"));
    let bin = out_dir.join(format!("{name}.bin"));
    let mut as_cmd = Command::new("as");
    as_cmd.args(["--32", "-o"]).arg(&obj);
    for define in defines {
        as_cmd.args(["--defsym", define]);
    }
    run(as_cmd.arg(src));
    run(Command::new("ld")
        .args(["-m", "elf_i386", "-Ttext", &format!("{base:#x}"), "-o"])
        .arg(&elf)
        .arg(&obj));
    run(Command::new("objcopy")
        .args(["-O", "binary", "-j", ".text"])
        .arg(&elf)
        .arg(&bin));
    fs::read(&bin).unwrap()
}

/// The two-stage real-mode test program: (MBR, stage 2).
pub fn bios_test_programs(root: &Path, out_dir: &Path) -> (Vec<u8>, Vec<u8>) {
    let mbr = assemble16(
        &root.join("xtask/src/mbr_test.S"),
        0x7C00,
        out_dir,
        "mbr_test",
        &[],
    );
    assert_eq!(mbr.len(), SECTOR, "MBR must be exactly 512 bytes");
    let stage2 = assemble16(
        &root.join("xtask/src/bios_test.S"),
        0x0600,
        out_dir,
        "bios_test",
        &[],
    );
    assert!(
        stage2.len() <= STAGE2_MAX,
        "stage 2 is {} bytes (max {STAGE2_MAX})",
        stage2.len()
    );
    (mbr, stage2)
}

/// A 1 MiB raw disk with the magic line for `label` at LBA 64 and, for the
/// boot disk, the test MBR and stage 2.
pub fn test_disk(path: &Path, label: &str, boot: Option<&(Vec<u8>, Vec<u8>)>) {
    let mut disk = vec![0u8; 1024 * 1024];
    if let Some((mbr, stage2)) = boot {
        disk[..SECTOR].copy_from_slice(mbr);
        disk[SECTOR..SECTOR + stage2.len()].copy_from_slice(stage2);
    }
    let magic = format!("[T] DISK {label} OK: CRABIOS_{label}_LBA64_MAGIC\r\n\0");
    let off = MAGIC_LBA * SECTOR;
    disk[off..off + magic.len()].copy_from_slice(magic.as_bytes());
    fs::write(path, disk).unwrap();
}

/// Format a FAT image of `size_kib` and copy `files` (`(path, contents)`) in.
pub fn fat_image(path: &Path, size_kib: u32, files: &[(&str, &[u8])], out_dir: &Path) {
    let _ = fs::remove_file(path);
    run(Command::new("mkfs.fat")
        .args(["-C", "-n", "CRABIOS"])
        .arg(path)
        .arg(size_kib.to_string()));
    for (dest, contents) in files {
        let parts: Vec<&str> = dest.split('/').collect();
        for i in 1..parts.len() {
            let dir = format!("::/{}", parts[..i].join("/"));
            // `mmd` fails if the directory exists; that is fine.
            let _ = Command::new("mmd").arg("-i").arg(path).arg(&dir).status();
        }
        let tmp = out_dir.join("fat-file.tmp");
        fs::write(&tmp, contents).unwrap();
        run(Command::new("mcopy")
            .arg("-o")
            .arg("-i")
            .arg(path)
            .arg(&tmp)
            .arg(format!("::/{dest}")));
    }
}

/// An unpartitioned FAT "superfloppy" with SYSLINUX installed.
pub fn syslinux_disk(path: &Path, cfg: &str, out_dir: &Path) {
    fat_image(
        path,
        16 * 1024,
        &[("syslinux.cfg", cfg.as_bytes())],
        out_dir,
    );
    run(Command::new("syslinux").arg("--install").arg(path));
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

const ESP_TYPE: [u8; 16] = [
    0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B,
];

/// A GPT disk of `total_sectors` with one EFI system partition holding the
/// contents of `fat` at LBA 2048.
pub fn gpt_disk(path: &Path, total_sectors: u64, fat: &Path) {
    let fat = fs::read(fat).unwrap();
    let first = 2048u64;
    let last = first + (fat.len() / SECTOR) as u64 - 1;
    assert!(last + 34 < total_sectors, "partition does not fit");
    let mut disk = vec![0u8; total_sectors as usize * SECTOR];

    // Protective MBR.
    let pe = 0x1BE;
    disk[pe + 1..pe + 4].copy_from_slice(&[0x00, 0x02, 0x00]);
    disk[pe + 4] = 0xEE;
    disk[pe + 5..pe + 8].copy_from_slice(&[0xFF, 0xFF, 0xFF]);
    disk[pe + 8..pe + 12].copy_from_slice(&1u32.to_le_bytes());
    disk[pe + 12..pe + 16]
        .copy_from_slice(&((total_sectors - 1).min(u32::MAX as u64) as u32).to_le_bytes());
    disk[510] = 0x55;
    disk[511] = 0xAA;

    // Partition entry array (128 x 128 bytes).
    let mut entries = vec![0u8; 128 * 128];
    entries[..16].copy_from_slice(&ESP_TYPE);
    entries[16..32].copy_from_slice(b"crabios-test-esp");
    entries[32..40].copy_from_slice(&first.to_le_bytes());
    entries[40..48].copy_from_slice(&last.to_le_bytes());
    for (i, c) in "crabios".encode_utf16().enumerate() {
        entries[56 + 2 * i..58 + 2 * i].copy_from_slice(&c.to_le_bytes());
    }
    let entries_crc = crc32(&entries);

    let header = |current: u64, backup: u64, entries_lba: u64| {
        let mut h = vec![0u8; SECTOR];
        h[..8].copy_from_slice(b"EFI PART");
        h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[24..32].copy_from_slice(&current.to_le_bytes());
        h[32..40].copy_from_slice(&backup.to_le_bytes());
        h[40..48].copy_from_slice(&34u64.to_le_bytes());
        h[48..56].copy_from_slice(&(total_sectors - 34).to_le_bytes());
        h[56..72].copy_from_slice(b"crabios-disk-gid");
        h[72..80].copy_from_slice(&entries_lba.to_le_bytes());
        h[80..84].copy_from_slice(&128u32.to_le_bytes());
        h[84..88].copy_from_slice(&128u32.to_le_bytes());
        h[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        let crc = crc32(&h[..92]);
        h[16..20].copy_from_slice(&crc.to_le_bytes());
        h
    };
    let at = |lba: u64| lba as usize * SECTOR;
    let backup_lba = total_sectors - 1;
    let backup_entries = total_sectors - 33;
    disk[at(1)..at(2)].copy_from_slice(&header(1, backup_lba, 2));
    disk[at(2)..at(2) + entries.len()].copy_from_slice(&entries);
    disk[at(backup_entries)..at(backup_entries) + entries.len()].copy_from_slice(&entries);
    disk[at(backup_lba)..at(backup_lba + 1)].copy_from_slice(&header(
        backup_lba,
        1,
        backup_entries,
    ));
    disk[at(first)..at(first) + fat.len()].copy_from_slice(&fat);
    fs::write(path, disk).unwrap();
}

/// A minimal relocatable bzImage (boot protocol 2.15) whose 64-bit entry
/// (`xtask/src/fake_kernel.S`) reports what it received on COM1.
pub fn fake_bzimage(root: &Path, out_dir: &Path) -> Vec<u8> {
    let obj = out_dir.join("fake_kernel.o");
    let bin = out_dir.join("fake_kernel.bin");
    run(Command::new("as")
        .args(["--64", "-o"])
        .arg(&obj)
        .arg(root.join("xtask/src/fake_kernel.S")));
    run(Command::new("objcopy")
        .args(["-O", "binary", "-j", ".text"])
        .arg(&obj)
        .arg(&bin));
    let mut pm = fs::read(&bin).unwrap();
    pm.resize(pm.len().next_multiple_of(4096), 0);

    let mut setup = vec![0u8; 2 * SECTOR]; // setup_sects = 1
    let put = |buf: &mut Vec<u8>, off: usize, bytes: &[u8]| {
        buf[off..off + bytes.len()].copy_from_slice(bytes)
    };
    put(&mut setup, 0x1F1, &[1]); // setup_sects
    put(&mut setup, 0x1F4, &((pm.len() / 16) as u32).to_le_bytes()); // syssize
    put(&mut setup, 0x1FE, &0xAA55u16.to_le_bytes()); // boot_flag
    put(&mut setup, 0x202, b"HdrS");
    put(&mut setup, 0x206, &0x020Fu16.to_le_bytes()); // version
    put(&mut setup, 0x211, &[0x01]); // loadflags: LOADED_HIGH
    put(&mut setup, 0x214, &0x0010_0000u32.to_le_bytes()); // code32_start
    put(&mut setup, 0x230, &0x0020_0000u32.to_le_bytes()); // kernel_alignment
    put(&mut setup, 0x234, &[1]); // relocatable_kernel
    put(&mut setup, 0x236, &0x0001u16.to_le_bytes()); // xloadflags: XLF_KERNEL_64
    put(&mut setup, 0x238, &0x7FFu32.to_le_bytes()); // cmdline_size
    put(&mut setup, 0x258, &0x0100_0000u64.to_le_bytes()); // pref_address
    put(&mut setup, 0x260, &0x0010_0000u32.to_le_bytes()); // init_size
    setup.extend_from_slice(&pm);
    setup
}

pub fn out_dir(root: &Path) -> PathBuf {
    let dir = root.join("target/qemu");
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(test)]
mod tests {
    use super::crc32;

    #[test]
    fn crc32_matches_reference() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }
}
