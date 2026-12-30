//! Opt-in integration checks against real local/network services.
//! Run with `cargo test -p extras --test live_services -- --ignored --nocapture`.
//! All network access goes through the local proxy on port 7893.

use extras::tts::{AudioCache, Engine, Synthesizer, BaiduCredentials};

const PROXY: &str = "http://127.0.0.1:7893";

#[test]
#[ignore = "requires the local proxy and the Edge read-aloud endpoint"]
fn edge_tts_streams_mp3() {
    let root = std::env::temp_dir().join("easydict-live-tts");
    let cache = AudioCache::new(&root);
    let synth = Synthesizer::new(&cache, Some(PROXY), BaiduCredentials::default(), "");
    let audio = synth.synthesize(Engine::Microsoft, "hello", "en-US", 1.0, 1.0).unwrap();
    assert_eq!(audio.extension, "mp3");
    assert!(audio.bytes.len() > 1024, "audio too short: {}", audio.bytes.len());
    // MP3 frame sync or ID3 tag.
    assert!(audio.bytes.starts_with(b"ID3") || audio.bytes[0] == 0xFF);
    eprintln!("Edge TTS produced {} bytes", audio.bytes.len());
}

#[test]
#[ignore = "requires Windows System.Speech voices"]
fn local_sapi_tts_writes_wav() {
    let root = std::env::temp_dir().join("easydict-live-tts");
    let cache = AudioCache::new(&root);
    let synth = Synthesizer::new(&cache, Some(PROXY), BaiduCredentials::default(), "");
    let audio = synth.synthesize(Engine::Local, "hello", "en-US", 1.0, 1.0).unwrap();
    assert_eq!(audio.extension, "wav");
    assert!(audio.bytes.starts_with(b"RIFF"));
    eprintln!("SAPI produced {} bytes", audio.bytes.len());
}

#[test]
#[ignore = "requires the local proxy and Baidu API credentials"]
fn baidu_tts_streams_mp3() {
    let key = std::env::var("EASYDICT_BAIDU_KEY").unwrap_or_default();
    let secret = std::env::var("EASYDICT_BAIDU_SECRET").unwrap_or_default();
    if key.is_empty() || secret.is_empty() {
        eprintln!("credentials not provided, skipping");
        return;
    }
    let root = std::env::temp_dir().join("easydict-live-tts");
    let cache = AudioCache::new(&root);
    let synth = Synthesizer::new(
        &cache, Some(PROXY),
        BaiduCredentials { api_key: key, secret_key: secret, ..Default::default() },
        "",
    );
    let audio = synth.synthesize(Engine::Baidu, "你好", "zh-CN", 1.0, 1.0).unwrap();
    assert!(audio.bytes.len() > 1024);
}

#[test]
#[ignore = "requires a running Anki with AnkiConnect"]
fn ankiconnect_reports_version() {
    let client = extras::anki::Client::new(extras::anki::DEFAULT_ENDPOINT, None);
    assert!(client.version().unwrap() >= 6);
}

#[test]
#[ignore = "requires the local proxy and an online translation engine"]
fn online_engine_list_is_reachable() {
    use extras::online::EngineStore;
    let dir = std::env::temp_dir().join("easydict-live-online");
    let store = EngineStore::open(dir.join("engines.json"), "en").unwrap();
    assert_eq!(store.list().len(), 2);
}
