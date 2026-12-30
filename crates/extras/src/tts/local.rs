//! Windows local TTS via the system SAPI voices, the desktop counterpart of
//! `LocalTts.kt` / the local branch of `TtsSynthesizer.kt`.
//!
//! The Android app asks the platform `TextToSpeech` engine to write a WAV file;
//! on Windows the same SAPI voices are reachable through `System.Speech` in
//! PowerShell, so no COM interop crate is needed. SAPI's legacy `Rate` covers
//! Android's rate (mapped to -10..10); pitch is applied through SSML prosody
//! (falling back to plain Speak if the voice rejects SSML).

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::{Error, Result};

const SCRIPT: &str = r#"
Add-Type -AssemblyName System.Speech
$s = New-Object System.Speech.Synthesis.SpeechSynthesizer
try {
  if ($env:ED_TTS_VOICE) {
    $s.SelectVoice($env:ED_TTS_VOICE)
  } else {
    $culture = [System.Globalization.CultureInfo]::new($env:ED_TTS_CULTURE)
    $s.SelectVoiceByHints([System.Speech.Synthesis.VoiceGender]::Neutral, [System.Speech.Synthesis.VoiceAge]::Adult, 0, $culture)
  }
} catch { }
$s.Rate = [int]$env:ED_TTS_RATE
$s.SetOutputToWaveFile($env:ED_TTS_WAV)
$text = [System.IO.File]::ReadAllText($env:ED_TTS_TEXT, [System.Text.Encoding]::UTF8)
$spoken = $false
if ($env:ED_TTS_PITCH) {
  $pitch = [double]$env:ED_TTS_PITCH
  if ([math]::Abs($pitch - 1.0) -gt 0.001) {
    try {
      $escaped = [System.Security.SecurityElement]::Escape($text)
      $delta = [int][math]::Round(($pitch - 1.0) * 100.0)
      $sign = if ($delta -ge 0) { "+" } else { "" }
      $ssml = '<speak version="1.0" xmlns="http://www.w3.org/2001/10/synthesis" xml:lang="' + $env:ED_TTS_CULTURE + '"><prosody pitch="' + $sign + $delta + '%">' + $escaped + '</prosody></speak>'
      $s.SpeakSsml($ssml)
      $spoken = $true
    } catch { }
  }
}
if (-not $spoken) { $s.Speak($text) }
$s.Dispose()
"#;

const LIST_VOICES: &str = r#"
Add-Type -AssemblyName System.Speech
$s = New-Object System.Speech.Synthesis.SpeechSynthesizer
foreach ($v in $s.GetInstalledVoices()) {
  if ($v.Enabled) {
    $i = $v.VoiceInfo
    Write-Output ($i.Name + "`t" + $i.Culture.Name)
  }
}
$s.Dispose()
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalVoice {
    pub name: String,
    pub culture: String,
}

#[derive(Debug, Clone, Default)]
pub struct LocalTts;

impl LocalTts {
    /// Installed SAPI voices (`name`, `culture`), newest system capabilities
    /// first. Returns an empty list if PowerShell/System.Speech is unavailable.
    pub fn voices() -> Vec<LocalVoice> {
        let output = {
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                std::process::Command::new("powershell")
                    .args(["-NoProfile", "-NonInteractive", "-Command", LIST_VOICES])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output()
            }
            #[cfg(not(windows))]
            {
                std::process::Command::new("powershell")
                    .args(["-NoProfile", "-NonInteractive", "-Command", LIST_VOICES])
                    .output()
            }
        };
        let Ok(output) = output else { return Vec::new() };
        if !output.status.success() {
            return Vec::new();
        }
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let (name, culture) = line.trim().split_once('\t')?;
                let name = name.trim();
                if name.is_empty() {
                    None
                } else {
                    Some(LocalVoice {
                        name: name.to_string(),
                        culture: culture.trim().to_string(),
                    })
                }
            })
            .collect()
    }

    /// Whether the installed voices (or the selected voice) can speak `tag`.
    /// Android probes `TextToSpeech.isLanguageAvailable`; on Windows the SAPI
    /// voice culture is the equivalent capability signal.
    pub fn supports(tag: &str, selected_voice: &str, voices: &[LocalVoice]) -> bool {
        let base = tag.split('-').next().unwrap_or(tag);
        let matched: Vec<&LocalVoice> = if selected_voice.is_empty() {
            voices.iter().collect()
        } else {
            voices.iter().filter(|v| v.name == selected_voice).collect()
        };
        if matched.is_empty() {
            return false;
        }
        matched.iter().any(|v| {
            v.culture
                .split('-')
                .next()
                .map(|c| c.eq_ignore_ascii_case(base))
                .unwrap_or(false)
        })
    }

    /// Synthesise WAV bytes for `text` using the voice of `tag` (e.g. `en-US`).
    pub fn synthesize(
        &self,
        text: &str,
        tag: &str,
        rate: f32,
        pitch: f32,
        voice: &str,
    ) -> Result<Vec<u8>> {
        if text.is_empty() { return Err(Error::Tts("empty text".into())); }
        let dir = std::env::temp_dir().join("easydict-local-tts");
        std::fs::create_dir_all(&dir)?;
        let stem = unique_name(text, tag, rate, pitch, voice);
        let text_path = dir.join(format!("{stem}.txt"));
        let wav_path: PathBuf = dir.join(format!("{stem}.wav"));
        std::fs::write(&text_path, text.as_bytes())?;

        let sapi_rate = ((rate.clamp(0.3, 2.5) - 1.0) * 10.0).round() as i32;
        let culture = if tag.is_empty() { "en-US" } else { tag };
        let pitch = pitch.clamp(0.5, 1.5);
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
                    .env("ED_TTS_PITCH", format!("{pitch:.3}"))
                    .env("ED_TTS_VOICE", voice)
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
                    .env("ED_TTS_PITCH", format!("{pitch:.3}"))
                    .env("ED_TTS_VOICE", voice)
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

fn unique_name(text: &str, tag: &str, rate: f32, pitch: f32, voice: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("{text}\0{tag}\0{rate}\0{pitch}\0{voice}"));
    let hash: String = hasher.finalize().iter().take(8).map(|b| format!("{b:02x}")).collect();
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    format!("easydict-{hash}-{nanos}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_distinct_temp_names() {
        let a = unique_name("hello", "en-US", 1.0, 1.0, "");
        let b = unique_name("hello", "en-US", 1.0, 1.0, "");
        assert_ne!(a, b);
        assert!(a.starts_with("easydict-"));
    }

    #[test]
    fn voice_support_matches_language_base() {
        let voices = vec![
            LocalVoice { name: "Microsoft Zira".into(), culture: "en-US".into() },
            LocalVoice { name: "Microsoft Huihui".into(), culture: "zh-CN".into() },
        ];
        assert!(LocalTts::supports("en-GB", "", &voices));
        assert!(LocalTts::supports("zh-CN", "Microsoft Huihui", &voices));
        assert!(!LocalTts::supports("ja-JP", "", &voices));
    }
}
