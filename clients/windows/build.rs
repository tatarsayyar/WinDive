//! Link native Windows resources only into the WinDive binary.
use std::{env, fs, path::PathBuf, process::Command};

fn sdk_compiler() -> Option<PathBuf> {
    let sdk = env::var_os("WindowsSdkDir")
        .map(PathBuf::from)
        .or_else(|| env::var_os("ProgramFiles(x86)").map(|p| PathBuf::from(p).join(r"Windows Kits\10")))?;
    let bin = sdk.join("bin");
    let mut candidates: Vec<_> = fs::read_dir(bin)
        .ok()?
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("10."))
        .map(|entry| entry.path().join(r"x64\rc.exe"))
        .filter(|file| file.is_file())
        .collect();
    candidates.sort();
    candidates.pop()
}

fn main() {
    if !cfg!(windows)
        || env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }
    for source in [
        "src/windive/windive.rc",
        "src/windive/notices.zip",
        "src/windive/windive.ico",
        "src/windive/live.ico",
        "../../LICENSE",
    ] {
        println!("cargo:rerun-if-changed={source}");
    }
    println!("cargo:rerun-if-env-changed=WindowsSdkDir");
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("src/windive/windows.manifest");
    println!("cargo:rerun-if-changed=src/windive/windows.manifest");
    println!("cargo:rustc-link-arg-bin=WinDive=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bin=WinDive=/MANIFESTINPUT:{}",manifest.display());
    let Some(rc) = sdk_compiler() else {
        println!("cargo:warning=Windows SDK resource compiler not found. WinDive resources are unavailable.");
        return;
    };
    let res = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("windive.res");
    let status = Command::new(rc)
        .args(["/nologo", "/fo"])
        .arg(&res)
        .arg("src/windive/windive.rc")
        .status()
        .expect("run Windows SDK resource compiler");
    assert!(status.success(), "WinDive resources could not be compiled");
    println!("cargo:rustc-link-arg-bin=WinDive={}", res.display());
}
