use std::env;
use std::path::PathBuf;
use std::process::Command;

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

    let status = Command::new("as")
        .args(["--64", "-o"])
        .arg(&shim_obj)
        .arg(&shim_src)
        .status()
        .expect("failed to run GNU as");
    assert!(status.success(), "as failed on shim16.S");

    let status = Command::new("ld")
        .args(["-m", "elf_x86_64", "-T"])
        .arg(&shim_ld)
        .arg("-o")
        .arg(&shim_elf)
        .arg(&shim_obj)
        .status()
        .expect("failed to run GNU ld");
    assert!(status.success(), "ld failed on shim16.o");

    let status = Command::new("objcopy")
        .args(["-O", "binary"])
        .arg(&shim_elf)
        .arg(&shim_bin)
        .status()
        .expect("failed to run objcopy");
    assert!(status.success(), "objcopy failed on shim16.elf");
}
