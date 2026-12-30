//! Native audio playback with `rodio`, the desktop counterpart of
//! `SoundPlayer.kt` (MDD `sound://` resources and synthesised TTS audio).
//!
//! A single background thread owns the OS audio sink and one `Player`, so
//! every new sound replaces the previous one and no audio state crosses the
//! Win32 UI thread.

use std::io::Cursor;
use std::sync::{Mutex, OnceLock, mpsc};

use rodio::{Decoder, DeviceSinkBuilder, Player};

enum Command {
    Play(Vec<u8>, f32),
    Stop,
}

#[derive(Debug)]
pub struct SoundPlayer {
    tx: Mutex<mpsc::Sender<Command>>,
}

impl SoundPlayer {
    pub fn start() -> Self {
        let (tx, rx) = mpsc::channel::<Command>();
        std::thread::Builder::new()
            .name("easydict-audio".into())
            .spawn(move || audio_thread(rx))
            .expect("failed to spawn audio thread");
        Self { tx: Mutex::new(tx) }
    }

    /// Play decoded audio bytes (mp3/wav/ogg/...), replacing the current sound.
    pub fn play(&self, bytes: &[u8], volume: f32) {
        if bytes.is_empty() { return; }
        if let Ok(tx) = self.tx.lock() {
            let _ = tx.send(Command::Play(bytes.to_vec(), volume));
        }
    }

    pub fn stop(&self) {
        if let Ok(tx) = self.tx.lock() { let _ = tx.send(Command::Stop); }
    }
}

fn audio_thread(rx: mpsc::Receiver<Command>) {
    // The device sink must outlive every Player connected to its mixer.
    let handle = match DeviceSinkBuilder::open_default_sink() {
        Ok(handle) => Some(handle),
        Err(e) => {
            tracing::warn!(%e, "no default audio output device");
            None
        }
    };
    let player: Option<Player> = handle.as_ref().map(|h| Player::connect_new(h.mixer()));
    while let Ok(cmd) = rx.recv() {
        let (Some(handle), Some(player)) = (&handle, &player) else { continue; };
        let _ = handle;
        match cmd {
            Command::Play(bytes, volume) => {
                let decoder = match Decoder::try_from(Cursor::new(bytes)) {
                    Ok(decoder) => decoder,
                    Err(e) => {
                        tracing::warn!(%e, "cannot decode audio resource");
                        continue;
                    }
                };
                player.clear();
                player.set_volume(volume.clamp(0.0, 1.0));
                player.append(decoder);
                player.play();
            }
            Command::Stop => player.clear(),
        }
    }
}

/// Process-wide player so `sound://` links and TTS share one output.
static PLAYER: OnceLock<SoundPlayer> = OnceLock::new();

pub fn global() -> &'static SoundPlayer {
    PLAYER.get_or_init(SoundPlayer::start)
}

pub fn play_bytes(bytes: &[u8], volume: f32) { global().play(bytes, volume); }

pub fn stop() {
    // Do not initialize the audio device just because a window was hidden.
    // `global()` would lazily spawn the audio thread and open the default
    // sink even when nothing has ever been played.
    if let Some(player) = PLAYER.get() {
        player.stop();
    }
}
