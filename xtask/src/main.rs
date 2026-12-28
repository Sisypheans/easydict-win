//! Build-time helper: design token generation, SDK verification and
//! bindgen regeneration. Invoked as `cargo xtask <command>` via .cargo/config.toml.

use std::path::PathBuf;

fn main() -> anyhow::Result<()> {
    let command = std::env::args().nth(1).unwrap_or_else(|| "help".into());
    match command.as_str() {
        "gen-tokens" => gen_tokens(),
        "verify-sdk" => verify_sdk(),
        "stage-release" => stage_release(),
        "gen-bindings" => {
            println!("Requires the unpacked 2.0.0-beta.3 SDK and libclang; regenerate bindings.rs manually with bindgen 0.73.2.");
            Ok(())
        }
        _ => {
            println!("commands: gen-tokens | verify-sdk | gen-bindings | stage-release");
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

/// Stage the runtime DLLs and resources next to the release executable.
/// `storage::install_dir()` is the exe's directory and `sdk_dir()` looks for
/// `<install dir>/sdk/bin` first, so a staged release can be launched by
/// double-clicking from any working directory.
fn stage_release() -> anyhow::Result<()> {
    let root = workspace_root();
    let out = root.join("target").join("release");
    let exe = out.join("easydict-win.exe");
    anyhow::ensure!(exe.is_file(), "release exe not found: {} (run cargo build --release first)", exe.display());
    let sdk = root.join("sdk");
    let bin_dst = out.join("sdk").join("bin");
    let res_dst = out.join("sdk").join("resources");
    std::fs::create_dir_all(&bin_dst)?;
    std::fs::create_dir_all(&res_dst)?;
    for dll in ["UltralightCore.dll", "WebCore.dll", "Ultralight.dll", "AppCore.dll"] {
        let src = sdk.join("bin").join(dll);
        anyhow::ensure!(src.is_file(), "missing {}", src.display());
        let dst = bin_dst.join(dll);
        std::fs::copy(&src, &dst)?;
        println!("{}: {} bytes", dst.display(), std::fs::metadata(&dst)?.len());
    }
    for res in ["cacert.pem", "icudt67l.dat"] {
        let src = sdk.join("resources").join(res);
        anyhow::ensure!(src.is_file(), "missing {}", src.display());
        let dst = res_dst.join(res);
        std::fs::copy(&src, &dst)?;
        println!("{}: {} bytes", dst.display(), std::fs::metadata(&dst)?.len());
    }
    println!("staged release: {} + sdk/", exe.display());
    Ok(())
}
