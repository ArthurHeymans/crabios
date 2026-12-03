use std::path::Path;

fn main() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let ld = Path::new(&manifest_dir).join("x86_64-coreboot.ld");
    println!("cargo:rerun-if-changed={}", ld.display());
    println!("cargo:rustc-link-arg-bin=crabios=-T{}", ld.display());
    println!("cargo:rustc-link-arg-bin=crabios=-no-pie");
    println!("cargo:rustc-link-arg-bin=crabios=--orphan-handling=error");
}
