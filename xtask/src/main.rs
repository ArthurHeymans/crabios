use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn run(cmd: &mut Command) {
    let status = cmd.status().unwrap_or_else(|e| panic!("failed to run {:?}: {}", cmd, e));
    assert!(status.success(), "command failed: {:?}", cmd);
}

fn build_rom(root: &Path) -> PathBuf {
    println!("==> Building crabios-coreboot (release, x86_64-unknown-none)...");
    run(Command::new("cargo")
        .current_dir(root)
        .args([
            "build",
            "--release",
            "--target",
            "x86_64-unknown-none",
            "-p",
            "crabios-coreboot",
        ]));

    let elf = root.join("target/x86_64-unknown-none/release/crabios");
    let base_rom_zst = root
        .parent()
        .unwrap()
        .join("CrabEFI-crabios/firmware/coreboot-qemu-q35.rom.zst");
    assert!(
        base_rom_zst.exists(),
        "missing base coreboot ROM at {}",
        base_rom_zst.display()
    );

    let out_dir = root.join("target/qemu");
    fs::create_dir_all(&out_dir).unwrap();
    let rom = out_dir.join("coreboot-crabios.rom");

    println!("==> Injecting crabios ELF into coreboot Q35 ROM...");
    run(Command::new("zstd")
        .args(["-d", "-f"])
        .arg(&base_rom_zst)
        .arg("-o")
        .arg(&rom));

    run(Command::new("cbfstool")
        .arg(&rom)
        .args(["add-payload", "-n", "fallback/payload", "-c", "lzma", "-f"])
        .arg(&elf));

    rom
}

fn build_test_disk(root: &Path) -> PathBuf {
    let out_dir = root.join("target/qemu");
    fs::create_dir_all(&out_dir).unwrap();
    let mbr_src = root.join("xtask/src/mbr_test.S");
    let mbr_obj = out_dir.join("mbr_test.o");
    let mbr_elf = out_dir.join("mbr_test.elf");
    let mbr_bin = out_dir.join("mbr_test.bin");
    let disk_img = out_dir.join("test-disk.img");

    println!("==> Assembling 16-bit real-mode MBR test sector...");
    run(Command::new("as").args(["--32", "-o"]).arg(&mbr_obj).arg(&mbr_src));
    run(Command::new("ld")
        .args(["-m", "elf_i386", "-Ttext", "0x7C00", "-o"])
        .arg(&mbr_elf)
        .arg(&mbr_obj));
    run(Command::new("objcopy")
        .args(["-O", "binary", "-j", ".text"])
        .arg(&mbr_elf)
        .arg(&mbr_bin));

    let mbr = fs::read(&mbr_bin).unwrap();
    assert_eq!(mbr.len(), 512, "MBR must be exactly 512 bytes, got {}", mbr.len());

    // Build a 1 MiB raw NVMe disk image: LBA 0 = MBR, LBA 1 = NVMe magic string.
    let mut disk = vec![0u8; 1024 * 1024];
    disk[..512].copy_from_slice(&mbr);
    let payload = b"[MBR] NVMe LBA 1 OK: CRABIOS_NVME_LBA1_MAGIC!\r\n\0";
    disk[512..512 + payload.len()].copy_from_slice(payload);
    fs::write(&disk_img, &disk).unwrap();

    // Build a second 1 MiB AHCI SATA disk image: LBA 1 = AHCI magic string.
    let sata_img = out_dir.join("test-sata.img");
    let mut sata = vec![0u8; 1024 * 1024];
    let sata_payload = b"[MBR] AHCI SATA LBA 1 OK: CRABIOS_AHCI_LBA1_MAGIC!\r\n\0";
    sata[512..512 + sata_payload.len()].copy_from_slice(sata_payload);
    fs::write(&sata_img, &sata).unwrap();

    disk_img
}

fn test_qemu(root: &Path) {
    let rom = build_rom(root);
    let disk = build_test_disk(root);
    let sata = root.join("target/qemu/test-sata.img");

    println!("==> Booting crabios in QEMU Q35 with NVMe + AHCI SATA test disks...");
    let output = Command::new("timeout")
        .args(["15", "qemu-system-x86_64"])
        .args([
            "-M", "q35",
            "-m", "512M",
            "-nographic",
            "-no-reboot",
            "-bios",
        ])
        .arg(&rom)
        .args([
            "-drive",
            &format!("file={},if=none,id=nvme0,format=raw", disk.display()),
            "-device",
            "nvme,serial=crabios0,drive=nvme0",
            "-drive",
            &format!("file={},if=none,id=sata0,format=raw", sata.display()),
            "-device",
            "ide-hd,drive=sata0,bus=ide.0",
            "-device",
            "isa-debug-exit,iobase=0xf4,iosize=0x04",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("failed to launch qemu-system-x86_64");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    println!("--- QEMU stdout ---\n{stdout}");
    if !stderr.is_empty() {
        eprintln!("--- QEMU stderr ---\n{stderr}");
    }

    // isa-debug-exit with value 0 exits QEMU with code (0 << 1) | 1 = 1.
    let expected_markers = [
        "[MBR] VGA 0xB8000 OK",
        "[MBR] INT 12h OK",
        "[MBR] E820 OK",
        "CRABIOS_NVME_LBA1_MAGIC!",
        "CRABIOS_AHCI_LBA1_MAGIC!",
        "[MBR] ALL TESTS PASSED!",
    ];

    for marker in expected_markers {
        assert!(
            stdout.contains(marker),
            "QEMU output missing expected marker: {:?}",
            marker
        );
    }
    println!("==> SUCCESS: All QEMU real-mode BIOS & NVMe tests passed!");
}

fn main() {
    let root = workspace_root();
    let cmd = std::env::args().nth(1).unwrap_or_else(|| "test-qemu".to_string());
    match cmd.as_str() {
        "build" => {
            let rom = build_rom(&root);
            println!("Built coreboot ROM: {}", rom.display());
        }
        "test-qemu" => test_qemu(&root),
        other => panic!("unknown xtask command: {other} (expected 'build' or 'test-qemu')"),
    }
}
