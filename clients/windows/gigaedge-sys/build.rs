//! Keep the native SDK independent of the resource and version build.
use std::{env, fs, path::Path};

fn main() {
    if !cfg!(windows)
        || env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }
    let root = Path::new("../vendor/gigaedge-tts");
    println!("cargo:rerun-if-changed={}", root.display());
    let mut build = cc::Build::new();
    build.cpp(true)
        .std("c++20")
        .flag_if_supported("/utf-8")
        .flag_if_supported("/EHsc")
        .define("NOMINMAX", None)
        .include(root.join("include"))
        .file(root.join("voice_bridge.cpp"))
        .file(root.join("ort_bridge.cpp"));
    for directory in ["acoustic", "text", "jsoncpp"] {
        let mut files: Vec<_> = fs::read_dir(root.join(directory)).expect("GigaEdge SDK source")
            .map(|entry| entry.expect("GigaEdge SDK source file").path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "cpp"))
            .collect();
        files.sort();
        build.files(files);
    }
    build.compile("windive_gigaedge");
}
