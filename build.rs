// Builds the SoftEther no-SNI shim (assets/nosni.c) to a fixed path the .deb picks up.
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/nosni.c");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    let dir = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("target/nosni");
    std::fs::create_dir_all(&dir).unwrap();
    let ok = Command::new("cc")
        .args(["-shared", "-fPIC", "-O2", "-Wall", "-o"])
        .arg(dir.join("libnosni.so"))
        .arg("assets/nosni.c")
        .arg("-ldl")
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        println!("cargo:warning=could not build assets/nosni.c; the .deb needs it");
    }
}
