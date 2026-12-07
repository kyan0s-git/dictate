//! llama.cpp's Metal backend uses Objective-C `@available` checks, which
//! compile to calls to `__isPlatformVersionAtLeast` from clang's runtime
//! library (`libclang_rt.osx.a`). rustc links with `cc` but does not add
//! that library, so link it here when building for macOS with Metal.

use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let macos = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "macos");
    let metal = std::env::var_os("CARGO_FEATURE_METAL").is_some();
    if !(macos && metal) {
        return;
    }
    let out = Command::new("clang")
        .arg("--print-runtime-dir")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    match out {
        Some(dir) if !dir.is_empty() => {
            println!("cargo:rustc-link-search=native={dir}");
            println!("cargo:rustc-link-lib=static=clang_rt.osx");
        }
        _ => println!("cargo:warning=clang runtime directory not found; linking may fail"),
    }
}
