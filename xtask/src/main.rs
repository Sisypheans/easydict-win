//! Build-time helper: design token generation, SDK verification and
//! bindgen regeneration. Invoked as `cargo xtask <command>` via .cargo/config.toml.

use std::path::PathBuf;

fn main() -> anyhow::Result<()> {
    let command = std::env::args().nth(1).unwrap_or_else(|| "help".into());
    match command.as_str() {
        "gen-tokens" => gen_tokens(),
        "verify-sdk" => verify_sdk(),
        "gen-bindings" => {
            println!("Requires the unpacked 2.0.0-beta.3 SDK and libclang; regenerate bindings.rs manually with bindgen 0.73.2.");
            Ok(())
        }
        _ => {
            println!("commands: gen-tokens | verify-sdk | gen-bindings");
            Ok(())
        }
    }
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

fn gen_tokens() -> anyhow::Result<()> {
    let path = workspace_root().join("design/tokens.toml");
    let raw = std::fs::read_to_string(&path)?;
    let parsed: toml::Value = toml::from_str(&raw)?;
    let radius = parsed.get("radius").and_then(|v| v.get("window")).and_then(|v| v.as_integer());
    println!("tokens OK: radius.window = {:?} (generated constants in next pass)", radius);
    Ok(())
}

/// Verify the SDK layout and that every C API symbol the host resolves is
/// actually exported by the unpacked DLLs. This catches ABI drift on an SDK
/// bump before the app ever tries to create a Renderer.
fn verify_sdk() -> anyhow::Result<()> {
    let root = workspace_root().join("sdk");
    anyhow::ensure!(root.is_dir(), "sdk directory not found: {}", root.display());
    let dir = root.join("bin");
    for dll in ["Ultralight.dll", "UltralightCore.dll", "WebCore.dll", "AppCore.dll"] {
        let p = dir.join(dll);
        anyhow::ensure!(p.is_file(), "missing {}", p.display());
        println!("{}: {} bytes", dll, std::fs::metadata(&p)?.len());
    }
    for entry in ["include/Ultralight/CAPI.h", "include/AppCore/CAPI.h"] {
        anyhow::ensure!(root.join(entry).is_file(), "missing header {}", entry);
    }
    let sdk = ultralight2_sys::Sdk::load(&dir)?;
    println!("Ultralight version: {}", sdk.version());
    println!("all C API exports resolved");
    Ok(())
}
