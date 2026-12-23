use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=src/alhazen/legacy.c");
    println!("cargo:rerun-if-env-changed=CPATH");
    if env::var_os("CARGO_FEATURE_ALHAZEN").is_none() {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let object = out.join("legacy.o");
    assert!(Command::new("cc")
        .args([
            "-std=gnu11",
            "-Wall",
            "-O2",
            "-fPIC",
            "-c",
            "src/alhazen/legacy.c",
            "-o"
        ])
        .arg(&object)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("ar")
        .arg("crs")
        .arg(out.join("liblegacy.a"))
        .arg(object)
        .status()
        .unwrap()
        .success());
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=legacy");
    println!("cargo:rustc-link-lib=dl");
}
