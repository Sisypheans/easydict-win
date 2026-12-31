//! Windows local TTS via WinRT `Windows.Media.SpeechSynthesis.SpeechSynthesizer`,
//! the desktop counterpart of `LocalTts.kt` / the local branch of
//! `TtsSynthesizer.kt`.
//!
//! Voices and their BCP-47 language tags come from `SpeechSynthesizer.AllVoices`;
//! synthesis returns an in-memory WAV stream, avoiding a PowerShell child
//! process and temporary files on every utterance.

use std::cell::Cell;
use std::time::Duration;

use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalVoice {
    pub name: String,
    pub culture: String,
}

#[derive(Debug, Clone, Default)]
pub struct LocalTts;

thread_local! {
    static COM_READY: Cell<bool> = const { Cell::new(false) };
}

fn ensure_com() {
    COM_READY.with(|ready| {
        if !ready.get() {
            unsafe {
                // WinRT requires an initialized COM apartment on each calling
                // thread; S_FALSE / RPC_E_CHANGED_MODE are harmless here.
                windows_sys::Win32::System::Com::CoInitializeEx(
                    std::ptr::null(),
                    windows_sys::Win32::System::Com::COINIT_MULTITHREADED as u32,
                );
            }
            ready.set(true);
        }
    });
}

fn winrt_error(context: &str, error: windows::core::Error) -> Error {
    Error::Tts(format!("{context}: {error}"))
}

fn voice_name_matches(listed: &str, selected: &str) -> bool {
    if listed.eq_ignore_ascii_case(selected) {
        return true;
    }
    // Saved SAPI desktop names carry a " Desktop" suffix; the same OneCore
    // voice exposed through WinRT omits it.
    selected
        .strip_suffix(" Desktop")
        .map(|name| listed.eq_ignore_ascii_case(name))
        .unwrap_or(false)
}

/// Minimal executor for blocking on a WinRT `IAsyncOperation` without pulling
/// in an async runtime. Completion wakes the parking thread through the waker.
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    use std::sync::Arc;
    use std::task::{Context, Poll, Wake, Waker};

    struct ThreadWaker(std::thread::Thread);
    impl Wake for ThreadWaker {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.unpark();
        }
    }

    let waker = Waker::from(Arc::new(ThreadWaker(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(value) => return value,
            Poll::Pending => std::thread::park_timeout(Duration::from_millis(50)),
        }
    }
}

fn select_voice(
    voice: &str,
    language_tag: &str,
) -> Option<windows::Media::SpeechSynthesis::VoiceInformation> {
    let voices = windows::Media::SpeechSynthesis::SpeechSynthesizer::AllVoices().ok()?;
    if !voice.trim().is_empty() {
        for candidate in voices {
            let name = candidate.DisplayName().map(|s| s.to_string_lossy()).unwrap_or_default();
            if voice_name_matches(&name, voice.trim()) {
                return Some(candidate);
            }
        }
        return None;
    }
    let wanted = language_tag.trim().to_ascii_lowercase();
    if wanted.is_empty() {
        return None;
    }
    let base = wanted.split('-').next().unwrap_or("").to_string();
    let mut base_match = None;
    for candidate in voices {
        let culture = candidate.Language().map(|s| s.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        if culture == wanted {
            return Some(candidate);
        }
        if base_match.is_none() && culture.split('-').next() == Some(base.as_str()) {
            base_match = Some(candidate);
        }
    }
    base_match
}

fn read_stream(stream: &windows::Media::SpeechSynthesis::SpeechSynthesisStream) -> Result<Vec<u8>> {
    use windows::core::Interface;
    use windows::Storage::Streams::{DataReader, IInputStream, InputStreamOptions};

    let size = stream.Size().map_err(|e| winrt_error("读取语音流大小失败", e))? as usize;
    if size == 0 {
        return Err(Error::Tts("WinRT 返回了空的语音流".to_string()));
    }
    let input = stream
        .cast::<IInputStream>()
        .map_err(|e| winrt_error("获取语音输入流失败", e))?;
    let reader = DataReader::CreateDataReader(&input).map_err(|e| winrt_error("创建语音读取器失败", e))?;
    reader
        .SetInputStreamOptions(InputStreamOptions::None)
        .map_err(|e| winrt_error("设置语音流读取选项失败", e))?;
    let loaded = block_on(
        reader
            .LoadAsync(size.min(u32::MAX as usize) as u32)
            .map_err(|e| winrt_error("读取语音流失败", e))?
            .into_future(),
    )
    .map_err(|e| winrt_error("读取语音流失败", e))? as usize;
    if loaded == 0 {
        return Err(Error::Tts("WinRT 返回了空的语音数据".to_string()));
    }
    let mut bytes = vec![0u8; loaded];
    reader.ReadBytes(&mut bytes).map_err(|e| winrt_error("读取语音数据失败", e))?;
    let _ = reader.Close();
    let _ = stream.Close();
    Ok(bytes)
}

fn synthesize_winrt(text: &str, language_tag: &str, rate: f32, pitch: f32, voice: &str) -> Result<Vec<u8>> {
    use windows::core::HSTRING;
    use windows::Media::SpeechSynthesis::SpeechSynthesizer;

    ensure_com();
    let synthesizer = SpeechSynthesizer::new().map_err(|e| winrt_error("创建 WinRT 语音合成器失败", e))?;
    if let Some(selected) = select_voice(voice, language_tag) {
        synthesizer.SetVoice(&selected).map_err(|e| winrt_error("选择本地语音失败", e))?;
    }
    if let Ok(options) = synthesizer.Options() {
        let _ = options.SetSpeakingRate(f64::from(rate.clamp(0.5, 6.0)));
        let _ = options.SetAudioPitch(f64::from(pitch.clamp(0.5, 2.0)));
    }
    let stream = block_on(
        synthesizer
            .SynthesizeTextToStreamAsync(&HSTRING::from(text))
            .map_err(|e| winrt_error("启动 WinRT 语音合成失败", e))?
            .into_future(),
    )
    .map_err(|e| winrt_error("WinRT 语音合成失败", e))?;
    read_stream(&stream)
}

impl LocalTts {
    /// Installed WinRT (OneCore) voices with their BCP-47 language tags.
    /// Returns an empty list if WinRT speech is unavailable.
    pub fn voices() -> Vec<LocalVoice> {
        use windows::Media::SpeechSynthesis::SpeechSynthesizer;

        ensure_com();
        let Ok(list) = SpeechSynthesizer::AllVoices() else {
            return Vec::new();
        };
        let mut voices = Vec::new();
        for voice in list {
            let name = voice.DisplayName().map(|s| s.to_string_lossy()).unwrap_or_default();
            let culture = voice.Language().map(|s| s.to_string_lossy()).unwrap_or_default();
            if name.is_empty() || culture.is_empty() {
                continue;
            }
            voices.push(LocalVoice { name, culture });
        }
        voices
    }

    /// Whether the installed voices (or the selected voice) can speak `tag`.
    /// Android probes `TextToSpeech.isLanguageAvailable`; WinRT voices expose
    /// their language through `VoiceInformation.Language`.
    pub fn supports(tag: &str, selected_voice: &str, voices: &[LocalVoice]) -> bool {
        let base = tag.split('-').next().unwrap_or(tag);
        let matched: Vec<&LocalVoice> = if selected_voice.is_empty() {
            voices.iter().collect()
        } else {
            voices
                .iter()
                .filter(|v| voice_name_matches(&v.name, selected_voice))
                .collect()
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
        if text.is_empty() {
            return Err(Error::Tts("empty text".into()));
        }
        let bytes = synthesize_winrt(text, tag, rate, pitch, voice)?;
        if bytes.len() < 44 {
            return Err(Error::Tts("WinRT produced an empty WAV".into()));
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_name_matches_legacy_desktop_suffix() {
        assert!(voice_name_matches("Microsoft Zira", "Microsoft Zira"));
        assert!(voice_name_matches("Microsoft Zira", "Microsoft Zira Desktop"));
        assert!(!voice_name_matches("Microsoft Zira", "Microsoft David Desktop"));
    }

    #[test]
    fn voice_support_matches_language_base() {
        let voices = vec![
            LocalVoice { name: "Microsoft Zira".into(), culture: "en-US".into() },
            LocalVoice { name: "Microsoft Huihui".into(), culture: "zh-CN".into() },
        ];
        assert!(LocalTts::supports("en-GB", "", &voices));
        assert!(LocalTts::supports("zh-CN", "Microsoft Huihui Desktop", &voices));
        assert!(!LocalTts::supports("ja-JP", "", &voices));
    }
}
