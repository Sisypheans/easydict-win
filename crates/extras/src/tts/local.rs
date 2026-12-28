//! Windows local TTS via the system SAPI voices, the desktop counterpart of
//! `LocalTts.kt` / the local branch of `TtsSynthesizer.kt`.
//!
//! The Android app asks the platform `TextToSpeech` engine to write a WAV file;
//! on Windows the same SAPI voices are reachable through `System.Speech` in
//! PowerShell, so no COM interop crate is needed. SAPI has no pitch control,
//! only the rate is mapped (Android's 0.3..2.5 -> SAPI -10..10).

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::{Error, Result};

const SCRIPT: &str = r#"
Add-Type -AssemblyName System.Speech
$s = New-Object System.Speech.Synthesis.SpeechSynthesizer
try {
  $culture = [System.Globalization.CultureInfo]::new($env:ED_TTS_CULTURE)
  $s.SelectVoiceByHints([System.Speech.Synthesis.VoiceGender]::Neutral, [System.Speech.Synthesis.VoiceAge]::Adult, 0, $culture)
} catch { }
$s.Rate = [int]$env:ED_TTS_RATE
$s.SetOutputToWaveFile($env:ED_TTS_WAV)
$s.Speak([System.IO.File]::ReadAllText($env:ED_TTS_TEXT, [System.Text.Encoding]::UTF8))
$s.Dispose()
"#;

#[derive(Debug, Clone, Default)]
pub struct LocalTts;

impl LocalTts {
    /// Synthesise WAV bytes for `text` using the voice of `tag` (e.g. `en-US`).
    pub fn synthesize(&self, text: &str, tag: &str, rate: f32) -> Result<Vec<u8>> {
        if text.is_empty() { return Err(Error::Tts("empty text".into())); }
        let dir = std::env::temp_dir().join("easydict-local-tts");
        std::fs::create_dir_all(&dir)?;
        let stem = unique_name(text, tag, rate);
        let text_path = dir.join(format!("{stem}.txt"));
        let wav_path: PathBuf = dir.join(format!("{stem}.wav"));
        std::fs::write(&text_path, text.as_bytes())?;

        let sapi_rate = ((rate.clamp(0.3, 2.5) - 1.0) * 10.0).round() as i32;
        let culture = if tag.is_empty() { "en-US" } else { tag };
        let output = {
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                std::process::Command::new("powershell")
                    .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
                    .creation_flags(CREATE_NO_WINDOW)
                    .env("ED_TTS_TEXT", &text_path)
                    .env("ED_TTS_WAV", &wav_path)
                    .env("ED_TTS_CULTURE", culture)
                    .env("ED_TTS_RATE", sapi_rate.to_string())
                    .output()
            }
            #[cfg(not(windows))]
            {
                std::process::Command::new("powershell")
                    .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
                    .env("ED_TTS_TEXT", &text_path)
                    .env("ED_TTS_WAV", &wav_path)
                    .env("ED_TTS_CULTURE", culture)
                    .env("ED_TTS_RATE", sapi_rate.to_string())
                    .output()
            }
        };
        let output = output.map_err(|e| Error::Tts(format!("cannot start System.Speech: {e}")))?;
        let bytes = std::fs::read(&wav_path).ok();
        let _ = std::fs::remove_file(&text_path);
        let _ = std::fs::remove_file(&wav_path);
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Tts(format!("System.Speech failed: {}", detail.trim())));
        }
        let bytes = bytes.ok_or_else(|| Error::Tts("System.Speech produced no WAV".into()))?;
        if bytes.len() < 44 { return Err(Error::Tts("System.Speech produced an empty WAV".into())); }
        Ok(bytes)
    }
}

fn unique_name(text: &str, tag: &str, rate: f32) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("{text}\0{tag}\0{rate}"));
    let hash: String = hasher.finalize().iter().take(8).map(|b| format!("{b:02x}")).collect();
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    format!("easydict-{hash}-{nanos}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_distinct_temp_names() {
        let a = unique_name("hello", "en-US", 1.0);
        let b = unique_name("hello", "en-US", 1.0);
        assert_ne!(a, b);
        assert!(a.starts_with("easydict-"));
    }
}
