//! Embed the Android launcher icon (`resources/app.ico`) as the executable's
//! first ICON resource with the Windows SDK resource compiler. No third-party
//! build crate is needed: the MSVC toolchain already ships rc.exe/link.exe.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=../../resources/app.rc");
    println!("cargo:rerun-if-changed=../../resources/app.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let resources = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../resources");
    let rc = find_rc().expect("Windows SDK rc.exe not found (Windows Kits/10/bin/*/x64)");
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("app_icon.res");
    let status = Command::new(&rc)
        .arg("/nologo")
        .arg(format!("/fo{}", out.display()))
        .arg("app.rc")
        .current_dir(&resources)
        .status()
        .unwrap_or_else(|e| panic!("failed to run {}: {e}", rc.display()));
    assert!(status.success(), "rc.exe failed for app.rc");
    // link.exe accepts .res directly as a linker input.
    println!("cargo:rustc-link-arg={}", out.display());
}

/// Pick the highest installed Windows 10/11 SDK's x64 resource compiler.
fn find_rc() -> Option<PathBuf> {
    let kits = PathBuf::from(
        std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".into()),
    )
    .join("Windows Kits")
    .join("10")
    .join("bin");
    let mut candidates: Vec<PathBuf> = std::fs::read_dir(kits)
        .ok()?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path().join("x64").join("rc.exe"))
        .filter(|path| path.is_file())
        .collect();
    candidates.sort();
    candidates.pop()
}
