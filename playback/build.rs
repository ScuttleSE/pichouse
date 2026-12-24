use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=src/alhazen/legacy.c");
    println!("cargo:rerun-if-changed=src/alhazen/dispatch.c");
    println!("cargo:rerun-if-changed=src/alhazen/adapter.h");
    println!("cargo:rerun-if-env-changed=PICHOUSE_FFMPEG_ROOT");
    println!("cargo:rerun-if-env-changed=CPATH");
    if env::var_os("CARGO_FEATURE_ALHAZEN").is_none() {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let archive = out.join("liblegacy.a");
    if archive.exists() {
        std::fs::remove_file(&archive).unwrap();
    }
    let mut ar = Command::new("ar");
    ar.arg("crs").arg(archive);
    let mut compile = |name: &str, flags: &[&str]| {
        let object = out.join(format!("{name}.o"));
        let source = if name == "dispatch" {
            "dispatch"
        } else {
            "legacy"
        };
        assert!(Command::new("cc")
            .args(["-std=gnu11", "-Wall", "-O2", "-fPIC", "-c"])
            .args(flags)
            .arg(format!("-DPH_ADAPTER={name}"))
            .arg(format!("src/alhazen/{source}.c"))
            .arg("-o")
            .arg(&object)
            .status()
            .unwrap()
            .success());
        ar.arg(object);
    };
    if let Ok(root) = env::var("PICHOUSE_FFMPEG_ROOT") {
        compile("dispatch", &["-DPH_MULTI"]);
        compile("system_adapter", &["-DPH_MAJOR=61"]);
        compile(
            "ffmpeg8",
            &["-DPH_MAJOR=62", &format!("-I{root}/8/include")],
        );
        compile(
            "ffmpeg9",
            &["-DPH_MAJOR=63", &format!("-I{root}/9/include")],
        );
    } else {
        compile("dispatch", &[]);
        compile("system_adapter", &[]);
    }
    assert!(ar.status().unwrap().success());
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=legacy");
    println!("cargo:rustc-link-lib=dl");
}
