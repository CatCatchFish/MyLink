use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/mylink.ico");
    println!("cargo:rerun-if-changed=assets/mylink.rc");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let assets_dir = manifest_dir.join("assets");
    let rc_file = assets_dir.join("mylink.rc");
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    if target_env == "gnu" {
        let obj = out_dir.join("mylink_icon.o");
        let status = Command::new("windres")
            .arg("-I")
            .arg(&assets_dir)
            .arg("-i")
            .arg(&rc_file)
            .arg("-O")
            .arg("coff")
            .arg("-o")
            .arg(&obj)
            .status();
        if let Ok(st) = status {
            if st.success() {
                println!("cargo:rustc-link-arg-bin=mylink-app={}", obj.display());
            } else {
                println!("cargo:warning=windres failed to compile Windows icon resource");
            }
        }
    } else if target_env == "msvc" {
        let res = out_dir.join("mylink_icon.res");
        let status = Command::new("rc")
            .arg("/fo")
            .arg(&res)
            .arg("/I")
            .arg(&assets_dir)
            .arg(&rc_file)
            .status();
        if let Ok(st) = status {
            if st.success() {
                println!("cargo:rustc-link-arg-bin=mylink-app={}", res.display());
            } else {
                println!("cargo:warning=rc.exe failed to compile Windows icon resource");
            }
        }
    }
}
