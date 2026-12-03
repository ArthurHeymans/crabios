//! Build, audit and test tasks for crabios.
//!
//! - `build`:     release payload, abort audit, coreboot ROMs.
//! - `audit`:     release payload and abort audit only.
//! - `test-qemu [SCENARIO...]`: build, audit, and run QEMU scenarios
//!   (default: all of `bios lfb syslinux native`).

mod audit;
mod elf;
mod images;
mod qemu;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use qemu::Scenario;

const SCENARIOS: &[&str] = &["bios", "lfb", "syslinux", "native"];

/// Base coreboot ROMs (see `firmware/README.md`).
const ROMS: &[(&str, &str)] = &[
    ("text", "firmware/coreboot-qemu-q35.rom.zst"),
    ("lfb", "firmware/coreboot-qemu-q35-lfb.rom.zst"),
];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

pub fn run(cmd: &mut Command) {
    let status = cmd
        .status()
        .unwrap_or_else(|e| panic!("failed to run {cmd:?}: {e} (is it installed?)"));
    assert!(status.success(), "command failed: {cmd:?}");
}

/// Release payload with `panic=immediate-abort`.
///
/// The flags are appended to `.cargo/config.toml`'s target rustflags with
/// `--config` (instead of replacing them through `RUSTFLAGS`), and the build
/// uses its own target directory so it never invalidates the normal
/// `cargo build` cache.
fn build_payload(root: &Path) -> PathBuf {
    println!("==> Building crabios-coreboot (release, panic=immediate-abort)...");
    run(Command::new("cargo").current_dir(root).args([
        "build",
        "--release",
        "--target",
        "x86_64-unknown-none",
        "--target-dir",
        "target/xtask",
        "-Z",
        "build-std=core,alloc",
        "--config",
        r#"target.x86_64-unknown-none.rustflags=["-Zunstable-options", "-Cpanic=immediate-abort"]"#,
        "-p",
        "crabios-coreboot",
    ]));
    root.join("target/xtask/x86_64-unknown-none/release/crabios")
}

fn audit(root: &Path, elf: &Path) {
    audit::run(elf, &root.join("xtask/panic-audit-allowlist.txt"));
}

/// Inject the payload into each base ROM; returns `(name, rom)` pairs.
fn pack_roms(root: &Path, elf: &Path) -> Vec<(&'static str, PathBuf)> {
    let out_dir = images::out_dir(root);
    ROMS.iter()
        .map(|&(name, base)| {
            let base = root.join(base);
            assert!(
                base.exists(),
                "missing base coreboot ROM {}",
                base.display()
            );
            let rom = out_dir.join(format!("coreboot-crabios-{name}.rom"));
            run(Command::new("zstd")
                .args(["-q", "-d", "-f"])
                .arg(&base)
                .arg("-o")
                .arg(&rom));
            run(Command::new("cbfstool")
                .arg(&rom)
                .args(["add-payload", "-n", "fallback/payload", "-c", "lzma", "-f"])
                .arg(elf));
            println!("==> Built {}", rom.display());
            (name, rom)
        })
        .collect()
}

fn rom<'a>(roms: &'a [(&str, PathBuf)], name: &str) -> &'a Path {
    &roms.iter().find(|(n, _)| *n == name).unwrap().1
}

/// Markers printed by `bios_test.S` for a full pass.
fn bios_markers(fb: bool) -> Vec<String> {
    let mut names = vec![
        "MODE", "INT12", "E820", "E801", "TIMER", "KBD", "NESTED", "RSDP", "SMBIOS", "EDD",
        "STRESS", "BOUNDS", "WRITE", "A20", "PCIBIOS", "RTC",
    ];
    names.push(if fb { "VBE" } else { "VGA" });
    let mut m: Vec<String> = names.iter().map(|n| format!("[T] {n} OK")).collect();
    if !fb {
        m.push("[T] VBE NONE".into());
    }
    for disk in ["NVME", "AHCI", "USB"] {
        m.push(format!("[T] DISK {disk} OK"));
    }
    m
}

/// NVMe boot disk with the test program plus AHCI and USB data disks.
fn bios_disks(root: &Path, out_dir: &Path, tag: &str) -> Vec<String> {
    let programs = images::bios_test_programs(root, out_dir);
    let nvme = out_dir.join(format!("{tag}-nvme.img"));
    let sata = out_dir.join(format!("{tag}-sata.img"));
    let usb = out_dir.join(format!("{tag}-usb.img"));
    images::test_disk(&nvme, "NVME", Some(&programs));
    images::test_disk(&sata, "AHCI", None);
    images::test_disk(&usb, "USB", None);
    [qemu::nvme(&nvme), qemu::ahci(&sata), qemu::usb(&usb)].concat()
}

fn scenario(root: &Path, roms: &[(&str, PathBuf)], name: &str) {
    let out_dir = images::out_dir(root);
    let s = match name {
        // All BIOS services from real mode; 2 MiB identity map (qemu64 CPU).
        "bios" => Scenario {
            name: "bios",
            rom: rom(roms, "text").into(),
            args: bios_disks(root, &out_dir, "bios"),
            done: "[T] ALL TESTS PASSED",
            expect: bios_markers(false),
            timeout: Duration::from_secs(120),
            screendump: None,
        },
        // Linear framebuffer + VBE, text rendered to the framebuffer, and the
        // 1 GiB-page identity map (`-cpu max` has pdpe1gb).
        "lfb" => Scenario {
            name: "lfb",
            rom: rom(roms, "lfb").into(),
            args: [
                bios_disks(root, &out_dir, "lfb"),
                vec!["-cpu".into(), "max".into()],
            ]
            .concat(),
            done: "[T] ALL TESTS PASSED",
            expect: bios_markers(true),
            timeout: Duration::from_secs(120),
            screendump: Some(out_dir.join("lfb.ppm")),
        },
        // A real bootloader: SYSLINUX from a FAT superfloppy. It only tries
        // the (missing) default kernel once `TIMEOUT 10` expires, which needs
        // the BIOS timer to tick.
        "syslinux" => {
            let disk = out_dir.join("syslinux.img");
            images::syslinux_disk(
                &disk,
                "SAY CRABIOS_SYSLINUX_SAY\nPROMPT 1\nTIMEOUT 10\nDEFAULT missing\n\
                 LABEL missing\n  KERNEL /does-not-exist\n",
                &out_dir,
            );
            Scenario {
                name: "syslinux",
                rom: rom(roms, "text").into(),
                args: qemu::nvme(&disk),
                done: "Loading /does-not-exist... failed",
                expect: vec![
                    "SYSLINUX".into(),
                    "CRABIOS_SYSLINUX_SAY".into(),
                    "boot:".into(),
                ],
                timeout: Duration::from_secs(60),
                screendump: None,
            }
        }
        // Direct Linux boot (crabefi-boot) of a BLS entry on a GPT/FAT disk.
        "native" => {
            let kernel = images::fake_bzimage(root, &out_dir);
            let fat = out_dir.join("native-esp.fat");
            let entry =
                b"title crabios native boot test\nlinux /vmlinuz-test\noptions console=ttyS0\n";
            images::fat_image(
                &fat,
                32 * 1024,
                &[
                    ("loader/entries/crabios.conf", entry),
                    ("vmlinuz-test", &kernel),
                ],
                &out_dir,
            );
            let disk = out_dir.join("native.img");
            images::gpt_disk(&disk, 80 * 2048, &fat);
            Scenario {
                name: "native",
                rom: rom(roms, "text").into(),
                args: qemu::nvme(&disk),
                done: "[K] DONE",
                expect: vec![
                    "Direct Linux boot (BLS)".into(),
                    "[K] CRABIOS_NATIVE_BOOT_OK".into(),
                    "[K] RSDP OK".into(),
                    "[K] E820 OK".into(),
                ],
                timeout: Duration::from_secs(60),
                screendump: None,
            }
        }
        other => panic!("unknown scenario {other:?} (expected one of {SCENARIOS:?})"),
    };
    qemu::run(&s, &out_dir);

    if let Some(ppm) = &s.screendump {
        // Test output must be visible as text on the framebuffer.
        let lit = qemu::lit_fraction(ppm, 640, 400);
        assert!(
            lit > 0.01,
            "framebuffer text console looks empty ({:.2}% lit) in {}",
            lit * 100.0,
            ppm.display()
        );
        println!(
            "==> Framebuffer text console: {:.1}% of the text area lit",
            lit * 100.0
        );
    }
}

fn main() {
    let root = workspace_root();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map_or("test-qemu", String::as_str);
    match cmd {
        "audit" => {
            let elf = build_payload(&root);
            audit(&root, &elf);
        }
        "build" => {
            let elf = build_payload(&root);
            audit(&root, &elf);
            pack_roms(&root, &elf);
        }
        "test-qemu" => {
            let elf = build_payload(&root);
            audit(&root, &elf);
            let roms = pack_roms(&root, &elf);
            let selected: Vec<&str> = if args.len() > 1 {
                args[1..].iter().map(String::as_str).collect()
            } else {
                SCENARIOS.to_vec()
            };
            for name in &selected {
                scenario(&root, &roms, name);
            }
            println!(
                "==> SUCCESS: QEMU scenarios passed: {}",
                selected.join(", ")
            );
        }
        other => panic!("unknown xtask command: {other} (expected build, audit or test-qemu)"),
    }
}
