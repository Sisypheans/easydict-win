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

fn verify_sdk() -> anyhow::Result<()> {
    let dir = workspace_root().join("sdk");
    anyhow::ensure!(dir.is_dir(), "sdk directory not found: {}", dir.display());
    for dll in ["Ultralight.dll", "WebCore.dll", "AppCore.dll"] {
        let p = dir.join("bin").join(dll);
        anyhow::ensure!(p.is_file(), "missing {}", p.display());
        println!("{}: {} bytes", dll, std::fs::metadata(&p)?.len());
    }
    Ok(())
}
