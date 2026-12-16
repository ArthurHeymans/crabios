//! Build, audit and test tasks for crabios.
//!
//! - `build`:     release payload, abort audit, coreboot ROMs.
//! - `audit`:     release payload and abort audit only.
//! - `clippy`:    lint the selected firmware target.
//! - `test-qemu [SCENARIO...]`: build, audit, and run QEMU scenarios
//!   (default: all scenarios supported by the selected architecture).
//! - `demo-gif`: record `docs/images/boot-menu.gif` from a scripted QEMU
//!   boot through the boot menu (x86_64; needs ImageMagick).
//! - `verify fast|qemu|miri|full`: the tiers CI runs. `fast` is fmt, clippy
//!   (all targets/features) and host unit tests; `qemu` is the abort audit
//!   plus every QEMU scenario on both architectures; `miri` runs the host
//!   tests under Miri; `full` is fast + qemu + miri.
//!   `verify` always covers both architectures and rejects `--arch`.
//!
//! All commands except `verify` accept `--arch i686` after the command
//! (default: x86_64).

mod audit;
mod demo;
mod elf;
mod images;
mod qemu;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use qemu::{Keys, Scenario, Screendump};

const LEGACY_SCENARIOS: &[&str] = &["bios", "lfb", "syslinux", "highmem", "menu"];
const I686_CPU: &str = "pentium3,-mmx,-sse";
const SCENARIOS: &[&str] = &["bios", "lfb", "syslinux", "native", "menu", "menu-fallback"];
/// First line of the boot menu.
const MENU_HEADING: &str = "Select a boot entry";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Arch {
    X86_64,
    I686,
}

impl Arch {
    fn name(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::I686 => "i686",
        }
    }

    fn target(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64-unknown-none",
            Self::I686 => "i686-unknown-none",
        }
    }

    fn scenarios(self) -> &'static [&'static str] {
        match self {
            Self::X86_64 => SCENARIOS,
            Self::I686 => LEGACY_SCENARIOS,
        }
    }

    fn out_dir(self, root: &Path) -> PathBuf {
        let mut dir = images::out_dir(root);
        if self == Self::I686 {
            dir.push("i686");
            std::fs::create_dir_all(&dir).expect("create i686 QEMU output directory");
        }
        dir
    }
}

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

fn firmware_cargo(root: &Path, arch: Arch, command: &str, target_dir: &str) -> Command {
    let target = arch.target();
    let mut cargo = Command::new("cargo");
    cargo
        .current_dir(root)
        .args([command, "--target", target, "--target-dir", target_dir]);
    if arch == Arch::I686 {
        cargo.args([
            "-Zbuild-std=core,alloc",
            "-Zbuild-std-features=compiler-builtins-mem",
        ]);
    }
    cargo
}

/// Release payload with `panic=immediate-abort` and relocations for the audit.
fn build_payload(root: &Path, arch: Arch) -> PathBuf {
    let target_dir = "target/xtask";
    let target = arch.target();
    let mut cargo = firmware_cargo(root, arch, "build", target_dir);
    println!("==> Building crabios-coreboot for {target} (release, panic=immediate-abort)...");
    let extra_flags = match arch {
        Arch::X86_64 => {
            r#"["-Crelocation-model=static", "-Zunstable-options", "-Cpanic=immediate-abort", "-Clink-arg=--emit-relocs"]"#
        }
        Arch::I686 => {
            r#"["-Crelocation-model=static", "-Ctarget-cpu=pentiumpro", "-Zunstable-options", "-Cpanic=immediate-abort", "-Clink-arg=--emit-relocs"]"#
        }
    };
    cargo.args([
        "--release",
        "-p",
        "crabios-coreboot",
        "--config",
        &format!("target.{target}.rustflags={extra_flags}"),
    ]);
    if arch == Arch::X86_64 {
        cargo.arg("-Zbuild-std=core,alloc");
    }
    run(&mut cargo);
    root.join(format!("{target_dir}/{target}/release/crabios"))
}

fn lint_firmware(root: &Path, arch: Arch) {
    let mut cargo = firmware_cargo(root, arch, "clippy", "target/xtask-clippy");
    run(cargo.args(["--workspace", "--", "--no-deps", "-D", "warnings"]));
}

/// `cargo ...` at the workspace root, for the host-side verify tiers.
fn host_cargo(root: &Path) -> Command {
    let mut cargo = Command::new("cargo");
    cargo.current_dir(root);
    cargo
}

fn verify_fast(root: &Path) {
    println!("==> verify fast: fmt");
    run(host_cargo(root).args(["fmt", "--all", "--check"]));
    run(host_cargo(root).args([
        "fmt",
        "--manifest-path",
        "xtask/Cargo.toml",
        "--",
        "--check",
    ]));

    println!(
        "==> verify fast: clippy (x86_64, ext4 feature, no-default-features, host tests, xtask, i686)"
    );
    run(host_cargo(root).args([
        "clippy",
        "--workspace",
        "--target",
        "x86_64-unknown-none",
        "--",
        "-D",
        "warnings",
    ]));
    run(host_cargo(root).args([
        "clippy",
        "--workspace",
        "--target",
        "x86_64-unknown-none",
        "--features",
        "crabios-core/ext4",
        "--",
        "-D",
        "warnings",
    ]));
    // No-default-features catches dead items that only native-boot/xhci
    // code keeps alive in the default configuration.
    run(host_cargo(root).args([
        "clippy",
        "-p",
        "crabios-core",
        "--no-default-features",
        "--target",
        "x86_64-unknown-none",
        "--",
        "-D",
        "warnings",
    ]));
    run(host_cargo(root).args([
        "clippy",
        "-p",
        "crabios-core",
        "--tests",
        "--target",
        "x86_64-unknown-linux-gnu",
        "--",
        "-D",
        "warnings",
    ]));
    run(host_cargo(root).args([
        "clippy",
        "--manifest-path",
        "xtask/Cargo.toml",
        "--all-targets",
        "--",
        "-D",
        "warnings",
    ]));
    lint_firmware(root, Arch::I686);

    println!("==> verify fast: unit tests");
    run(host_cargo(root).args([
        "test",
        "-p",
        "crabios-core",
        "--lib",
        "--target",
        "x86_64-unknown-linux-gnu",
    ]));
    run(host_cargo(root).args([
        "test",
        "-p",
        "crabios-coreboot",
        "--lib",
        "--target",
        "x86_64-unknown-linux-gnu",
    ]));
    run(host_cargo(root).args(["test", "--manifest-path", "xtask/Cargo.toml"]));
}

fn test_qemu(root: &Path, arch: Arch, selected: &[&str]) {
    for name in selected {
        assert!(
            arch.scenarios().contains(name),
            "scenario {name:?} not supported for this build; expected one of {:?}",
            arch.scenarios()
        );
    }
    let elf = build_payload(root, arch);
    audit(root, &elf, arch);
    let roms = pack_roms(root, &elf, arch);
    for name in selected {
        scenario(root, &roms, name, arch);
    }
    println!(
        "==> SUCCESS: QEMU scenarios passed ({}): {}",
        arch.name(),
        selected.join(", ")
    );
}

fn verify_qemu(root: &Path) {
    for arch in [Arch::X86_64, Arch::I686] {
        test_qemu(root, arch, arch.scenarios());
    }
}

/// Packages whose host tests run under Miri (listed explicitly so a new
/// package opts in deliberately rather than inheriting interpreter noise
/// from firmware-only code paths).
const MIRI_PACKAGES: &[&str] = &["crabios-core", "crabios-coreboot"];

fn verify_miri(root: &Path) {
    println!("==> verify miri: {}", MIRI_PACKAGES.join(", "));
    for package in MIRI_PACKAGES {
        run(host_cargo(root).args([
            "miri",
            "test",
            "-p",
            package,
            "--lib",
            "--target",
            "x86_64-unknown-linux-gnu",
        ]));
    }
}

fn audit(root: &Path, elf: &Path, arch: Arch) {
    audit::run(
        elf,
        &root.join("xtask/panic-audit-allowlist.txt"),
        arch.name(),
    );
}

/// Inject the payload into each base ROM; returns `(name, rom)` pairs.
fn pack_roms(root: &Path, elf: &Path, arch: Arch) -> Vec<(&'static str, PathBuf)> {
    let out_dir = arch.out_dir(root);
    ROMS.iter()
        .map(|&(name, base)| {
            let base = root.join(base);
            assert!(
                base.exists(),
                "missing base coreboot ROM {}",
                base.display()
            );
            let rom = out_dir.join(format!("coreboot-crabios-{name}.rom"));
            pack_rom(&base, elf, &rom);
            (name, rom)
        })
        .collect()
}

fn pack_rom(base: &Path, elf: &Path, rom: &Path) {
    run(Command::new("zstd")
        .args(["-q", "-d", "-f"])
        .arg(base)
        .arg("-o")
        .arg(rom));
    run(Command::new("cbfstool")
        .arg(rom)
        .args(["add-payload", "-n", "fallback/payload", "-c", "lzma", "-f"])
        .arg(elf));
    println!("==> Built {}", rom.display());
}

fn rom<'a>(roms: &'a [(&str, PathBuf)], name: &str) -> &'a Path {
    &roms.iter().find(|(n, _)| *n == name).unwrap().1
}

/// The PS/2 key `bios_test.S` waits for in its `KBD IRQ` test.
const BIOS_TEST_KEYS: &[Keys] = &[Keys {
    after: "[T] KBD IRQ WAIT",
    send: &["a"],
}];

/// Markers printed by `bios_test.S` for a full pass.
fn bios_markers(fb: bool) -> Vec<String> {
    let mut names = vec![
        "REBOOT", "MODE", "STACK", "INT12", "E820", "E801", "TIMER", "KBD", "KBD IRQ", "NESTED",
        "RSDP", "SMBIOS", "EDD", "STRESS", "BOUNDS", "WRITE", "A20", "PCIBIOS", "RTC",
    ];
    names.push(if fb { "VBE" } else { "VGA" });
    let mut m: Vec<String> = names.iter().map(|n| format!("[T] {n} OK")).collect();
    // The Q35 firmware supplies one MCFG allocation. Legacy PCI fallback
    // would otherwise let the disk tests pass even with a broken parser.
    m.push("PCI: using 1 ECAM allocation(s)".into());
    if !fb {
        m.push("[T] VBE NONE".into());
    }
    for disk in ["NVME", "AHCI", "USB"] {
        m.push(format!("[T] DISK {disk} OK"));
    }
    m
}

/// NVMe boot disk with the test program plus AHCI and USB data disks.
fn bios_disks(root: &Path, out_dir: &Path, tag: &str, usb_controller: &str) -> Vec<String> {
    let programs = images::bios_test_programs(root, out_dir);
    let nvme = out_dir.join(format!("{tag}-nvme.img"));
    let sata = out_dir.join(format!("{tag}-sata.img"));
    let usb = out_dir.join(format!("{tag}-usb.img"));
    images::test_disk(&nvme, "NVME", Some(&programs));
    images::test_disk(&sata, "AHCI", None);
    images::test_disk(&usb, "USB", None);
    [
        qemu::nvme(&nvme),
        qemu::ahci(&sata),
        qemu::usb(&usb, usb_controller),
    ]
    .concat()
}

/// A GPT disk `<name>.img` whose FAT system partition holds a BLS entry
/// for the fake bzImage (`fake_kernel.S`), plus `extra` files.
fn bls_disk(root: &Path, out_dir: &Path, name: &str, extra: &[(&str, &[u8])]) -> PathBuf {
    let kernel = images::fake_bzimage(root, out_dir);
    let fat = out_dir.join(format!("{name}-esp.fat"));
    let entry = b"title crabios native boot test\nsort-key 2\nlinux /vmlinuz-test\n\
                  options console=ttyS0\n";
    let mut files = vec![
        ("loader/entries/crabios.conf", &entry[..]),
        ("vmlinuz-test", &kernel),
    ];
    files.extend_from_slice(extra);
    images::fat_image(&fat, 32 * 1024, &files, out_dir);
    let disk = out_dir.join(format!("{name}.img"));
    images::gpt_disk(&disk, 80 * 2048, &fat);
    disk
}

fn native_disk(root: &Path, out_dir: &Path) -> PathBuf {
    bls_disk(root, out_dir, "native", &[])
}

/// [`native_disk`] with a `broken kernel` entry sorted first. Its kernel is
/// an ELF object where a bzImage belongs, so loading it fails.
fn broken_first_disk(root: &Path, out_dir: &Path) -> PathBuf {
    images::fake_bzimage(root, out_dir);
    let elf = std::fs::read(out_dir.join("fake_kernel.o")).unwrap();
    let entry = b"title broken kernel\nsort-key 1\nlinux /vmlinux-elf\n";
    bls_disk(
        root,
        out_dir,
        "broken-first",
        &[("loader/entries/broken.conf", entry), ("vmlinux-elf", &elf)],
    )
}

fn scenario(root: &Path, roms: &[(&str, PathBuf)], name: &str, arch: Arch) {
    let out_dir = arch.out_dir(root);
    let mut s = match name {
        // All BIOS services from real mode; 2 MiB identity map (qemu64 CPU).
        "bios" | "highmem" => Scenario {
            name: if name == "highmem" { "highmem" } else { "bios" },
            rom: rom(roms, "text").into(),
            args: bios_disks(root, &out_dir, name, "qemu-xhci"),
            done: "[T] ALL TESTS PASSED",
            expect: bios_markers(false),
            timeout: Duration::from_secs(120),
            reject: vec![],
            keys: BIOS_TEST_KEYS,
            screendump: None,
        },
        // Linear framebuffer + VBE, text rendered to the framebuffer, and the
        // 1 GiB-page identity map (`-cpu max` has pdpe1gb).
        "lfb" => Scenario {
            name: "lfb",
            rom: rom(roms, "lfb").into(),
            args: bios_disks(root, &out_dir, "lfb", "qemu-xhci"),
            done: "[T] ALL TESTS PASSED",
            expect: bios_markers(true),
            timeout: Duration::from_secs(120),
            reject: vec![],
            keys: BIOS_TEST_KEYS,
            screendump: Some(Screendump {
                after: "[T] ALL TESTS PASSED",
                path: out_dir.join("lfb.ppm"),
            }),
        },
        // A real bootloader: SYSLINUX from a FAT superfloppy. It only tries
        // the (missing) default kernel once `TIMEOUT 10` expires, which needs
        // the BIOS timer to tick. Then a label typed on the PS/2 keyboard
        // reaches it through INT 09h and INT 16h.
        "syslinux" => {
            let disk = out_dir.join("syslinux.img");
            images::syslinux_disk(
                &disk,
                "SAY CRABIOS_SYSLINUX_SAY\nPROMPT 1\nTIMEOUT 10\nDEFAULT missing\n\
                 LABEL missing\n  KERNEL /does-not-exist\n\
                 LABEL typed\n  KERNEL /typed-on-ps2\n",
                &out_dir,
            );
            Scenario {
                name: "syslinux",
                rom: rom(roms, "text").into(),
                args: qemu::nvme(&disk),
                done: "Loading /typed-on-ps2... failed",
                expect: vec![
                    "SYSLINUX".into(),
                    "CRABIOS_SYSLINUX_SAY".into(),
                    "boot:".into(),
                    "Loading /does-not-exist... failed".into(),
                ],
                timeout: Duration::from_secs(60),
                reject: vec![],
                keys: &[Keys {
                    after: "Loading /does-not-exist... failed",
                    send: &["t", "y", "p", "e", "d", "ret"],
                }],
                screendump: None,
            }
        }
        // Direct Linux boot (crabefi-boot) of a BLS entry on a GPT/FAT disk.
        // The protective MBR has no boot code, so this is the only entry
        // and no menu is shown.
        "native" => {
            let disk = native_disk(root, &out_dir);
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
                reject: vec![MENU_HEADING.into()],
                keys: &[],
                screendump: None,
            }
        }
        // The boot menu, drawn on the linear framebuffer and checked with a
        // screenshot before the first key. x86-64: a broken and a working
        // direct Linux entry
        // and SYSLINUX; the user picks the broken entry, gets the menu back
        // with the error, and picks SYSLINUX. i686: two SYSLINUX disks; the
        // countdown boots the first.
        "menu" => {
            let syslinux = |name: &str, marker: &str| {
                let disk = out_dir.join(format!("menu-{name}.img"));
                images::syslinux_disk(
                    &disk,
                    &format!("SAY {marker}\nPROMPT 1\nTIMEOUT 0\n"),
                    &out_dir,
                );
                disk
            };
            let (args, keys, done, mut expect, reject) = match arch {
                Arch::X86_64 => (
                    [
                        qemu::nvme(&broken_first_disk(root, &out_dir)),
                        qemu::ahci(&syslinux("sata", "CRABIOS_MENU_SYSLINUX")),
                    ]
                    .concat(),
                    &[
                        Keys {
                            after: MENU_HEADING,
                            send: &["1"],
                        },
                        Keys {
                            after: "broken kernel did not boot",
                            send: &["end", "ret"],
                        },
                    ][..],
                    "CRABIOS_MENU_SYSLINUX",
                    vec![
                        "crabios native boot test".to_string(),
                        "BLS · NVMe ns1".into(),
                        "Booting broken kernel in 3 s.".into(),
                        "broken kernel did not boot".into(),
                        "Booting SYSLINUX (MBR · SATA port 0)".into(),
                    ],
                    vec!["[K] CRABIOS_NATIVE_BOOT_OK".to_string()],
                ),
                Arch::I686 => (
                    [
                        qemu::nvme(&syslinux("first", "CRABIOS_MENU_FIRST")),
                        qemu::ahci(&syslinux("second", "CRABIOS_MENU_SECOND")),
                    ]
                    .concat(),
                    &[][..],
                    "CRABIOS_MENU_FIRST",
                    vec!["Booting SYSLINUX in 3 s.".to_string()],
                    vec!["CRABIOS_MENU_SECOND".to_string()],
                ),
            };
            expect.push(MENU_HEADING.into());
            Scenario {
                name: "menu",
                rom: rom(roms, "lfb").into(),
                args,
                done,
                expect,
                timeout: Duration::from_secs(60),
                reject,
                keys,
                screendump: Some(Screendump {
                    after: MENU_HEADING,
                    path: out_dir.join("menu.ppm"),
                }),
            }
        }
        // Nobody at the keyboard: the countdown tries the broken entry,
        // falls through, and boots the working kernel.
        "menu-fallback" => Scenario {
            name: "menu-fallback",
            rom: rom(roms, "text").into(),
            args: qemu::nvme(&broken_first_disk(root, &out_dir)),
            done: "[K] DONE",
            expect: vec![
                MENU_HEADING.into(),
                "broken kernel did not boot".into(),
                "[K] CRABIOS_NATIVE_BOOT_OK".into(),
            ],
            timeout: Duration::from_secs(60),
            reject: vec![],
            keys: &[],
            screendump: None,
        },
        other => panic!("unknown scenario {other:?} (expected one of {SCENARIOS:?})"),
    };
    if arch == Arch::I686 {
        // Match the Pentium Pro integer baseline: no long mode, MMX or SSE.
        s.args.extend(["-cpu".into(), I686_CPU.into()]);
        s.expect
            .push("32-bit Rust BIOS + 16-bit real-mode shim".into());
        if matches!(name, "bios" | "lfb" | "highmem") {
            s.expect.push("[T] FLAT32 OK".into());
        }
        if name == "highmem" {
            s.args.extend(["-m".into(), "5G".into()]);
            s.expect.push("[T] E820 HIGH OK".into());
        }
    } else if name == "lfb" {
        s.args.extend(["-cpu".into(), "max".into()]);
    }
    let log = qemu::run(&s, &out_dir);
    if name == "highmem" {
        let pool = log
            .lines()
            .find_map(|line| line.split_once("Reserved BIOS pool: ").map(|(_, r)| r))
            .expect("firmware must report its reserved BIOS pool");
        let (_, end) = pool.split_once("..").expect("BIOS pool range");
        let end = u64::from_str_radix(
            end.split_whitespace()
                .next()
                .unwrap()
                .trim_start_matches("0x"),
            16,
        )
        .unwrap();
        assert!(end <= 1u64 << 32, "i686 BIOS pool above 4 GiB: {pool}");
    }

    if let Some(Screendump { path: ppm, .. }) = &s.screendump {
        // Test output must be visible as text on the framebuffer, inside
        // the centred grid and nowhere else.
        let light = qemu::text_grid_light(ppm);
        assert!(
            light.inside > 0.01,
            "framebuffer text console looks empty ({:.2}% lit) in {}",
            light.inside * 100.0,
            ppm.display()
        );
        assert_eq!(
            light.outside,
            0,
            "lit pixels outside the centred text grid in {}",
            ppm.display()
        );
        println!(
            "==> Framebuffer text console: {:.1}% of the text area lit",
            light.inside * 100.0
        );
    }
}

fn main() {
    let root = workspace_root();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut args = args.iter().map(String::as_str);
    let cmd = args.next().unwrap_or("test-qemu");
    let mut args = args.peekable();
    let (arch, arch_explicit) = if args.next_if_eq(&"--arch").is_some() {
        (
            match args.next() {
                Some("i686") => Arch::I686,
                Some("x86_64") => Arch::X86_64,
                _ => panic!("expected --arch i686 or --arch x86_64"),
            },
            true,
        )
    } else {
        (Arch::X86_64, false)
    };
    match cmd {
        "clippy" => {
            assert!(args.next().is_none(), "unexpected arguments for clippy");
            lint_firmware(&root, arch);
        }
        "audit" => {
            assert!(args.next().is_none(), "unexpected arguments for audit");
            let elf = build_payload(&root, arch);
            audit(&root, &elf, arch);
        }
        "build" => {
            assert!(args.next().is_none(), "unexpected arguments for build");
            let elf = build_payload(&root, arch);
            audit(&root, &elf, arch);
            pack_roms(&root, &elf, arch);
        }
        "demo-gif" => {
            assert!(args.next().is_none(), "unexpected arguments for demo-gif");
            assert!(arch == Arch::X86_64, "demo-gif records the x86_64 build");
            let elf = build_payload(&root, arch);
            audit(&root, &elf, arch);
            let roms = pack_roms(&root, &elf, arch);
            demo::record(
                &root,
                rom(&roms, "text"),
                &arch.out_dir(&root),
                &root.join("docs/images/boot-menu.gif"),
            );
        }
        "test-qemu" => {
            let selected: Vec<&str> = if args.peek().is_some() {
                args.collect()
            } else {
                arch.scenarios().to_vec()
            };
            test_qemu(&root, arch, &selected);
        }
        "verify" => {
            assert!(
                !arch_explicit,
                "verify runs both architectures; drop --arch"
            );
            match args.next() {
                Some("fast") => {
                    assert!(
                        args.next().is_none(),
                        "unexpected arguments for verify fast"
                    );
                    verify_fast(&root);
                }
                Some("qemu") => {
                    assert!(
                        args.next().is_none(),
                        "unexpected arguments for verify qemu"
                    );
                    verify_qemu(&root);
                }
                Some("miri") => {
                    assert!(
                        args.next().is_none(),
                        "unexpected arguments for verify miri"
                    );
                    verify_miri(&root);
                }
                Some("full") => {
                    assert!(
                        args.next().is_none(),
                        "unexpected arguments for verify full"
                    );
                    verify_fast(&root);
                    verify_qemu(&root);
                    verify_miri(&root);
                }
                other => {
                    panic!("expected verify tier fast, qemu, miri or full, got {other:?}")
                }
            }
            println!("==> SUCCESS: verify passed");
        }
        other => panic!(
            "unknown xtask command: {other} (expected build, audit, clippy, demo-gif, test-qemu or verify)"
        ),
    }
}
