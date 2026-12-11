use std::env;
use std::path::PathBuf;
use std::process::Command;

#[path = "src/gdt.rs"]
mod gdt;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let shim_src = manifest_dir.join("src/shim16.S");
    let shim_ld = manifest_dir.join("shim16.ld");
    let shim_obj = out_dir.join("shim16.o");
    let shim_elf = out_dir.join("shim16.elf");
    let shim_bin = out_dir.join("shim16.bin");

    println!("cargo:rerun-if-changed={}", shim_src.display());
    println!("cargo:rerun-if-changed={}", shim_ld.display());

    let (as_flag, ld_emul, rust64) = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => ("--64", "elf_x86_64", "RUST64=1"),
        Ok("x86") => ("--32", "elf_i386", "RUST64=0"),
        _ => panic!("crabios requires an x86 or x86_64 target"),
    };
    println!("cargo:rerun-if-changed=src/gdt.rs");
    let bytes: Vec<_> = gdt::GDT.into_iter().flat_map(u64::to_le_bytes).collect();
    std::fs::write(out_dir.join("gdt.bin"), bytes).unwrap();
    let status = Command::new("as")
        .current_dir(&out_dir)
        .args([as_flag, "--defsym", rust64, "-o"])
        .arg(&shim_obj)
        .arg(&shim_src)
        .status()
        .expect("failed to run GNU as");
    assert!(status.success(), "as failed on shim16.S");

    let status = Command::new("ld")
        .args(["-m", ld_emul, "-T"])
        .arg(&shim_ld)
        .arg("-o")
        .arg(&shim_elf)
        .arg(&shim_obj)
        .status()
        .expect("failed to run GNU ld");
    assert!(status.success(), "ld failed on shim16.o");

    // Check Rust against the linked addresses, not another list of offsets.
    let symbols = Command::new("objdump")
        .arg("-t")
        .arg(&shim_elf)
        .output()
        .unwrap();
    assert!(symbols.status.success(), "objdump failed on shim16.elf");
    let mut offsets = String::new();
    for line in std::str::from_utf8(&symbols.stdout).unwrap().lines() {
        let mut fields = line.split_whitespace();
        let Some(address) = fields.next() else {
            continue;
        };
        let Some(name) = fields.next_back() else {
            continue;
        };
        if name.starts_with("hdr_") || name.starts_with("BR_") {
            offsets.push_str(&format!("const {name}: usize = 0x{address};\n"));
        }
    }
    std::fs::write(out_dir.join("offsets.rs"), offsets).unwrap();

    let status = Command::new("objcopy")
        .args(["-O", "binary"])
        .arg(&shim_elf)
        .arg(&shim_bin)
        .status()
        .expect("failed to run objcopy");
    assert!(status.success(), "objcopy failed on shim16.elf");
}
