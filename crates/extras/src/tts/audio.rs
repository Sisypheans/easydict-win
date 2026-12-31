//! Native audio playback with `rodio`, the desktop counterpart of
//! `SoundPlayer.kt` (MDD `sound://` resources and synthesised TTS audio).
//!
//! A single background thread owns the OS audio sink and one `Player`, so
//! every new sound replaces the previous one and no audio state crosses the
//! Win32 UI thread. The sink is opened lazily for playback and dropped as
//! soon as the queue is empty or playback is stopped; keeping an active WASAPI
//! render stream open in a tray-only process prevents Windows from entering
//! automatic sleep.

use std::io::Cursor;
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::Duration;

use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Player};

enum Command {
    Play(Vec<u8>, f32),
    Stop,
}

/// Field order matters: the `Player` must be dropped before the device sink
/// that owns its mixer. Dropping the sink closes the native audio stream.
struct AudioSession {
    player: Player,
    _sink: MixerDeviceSink,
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
    let mut session: Option<AudioSession> = None;
    loop {
        // While idle (no sink open) block until a command arrives. While a
        // sink is open, poll so we can close it promptly once playback ends.
        let next = if session.is_some() {
            match rx.recv_timeout(Duration::from_millis(40)) {
                Ok(cmd) => Some(cmd),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => break,
            }
        };

        if session.as_ref().is_some_and(|s| s.player.empty()) {
            session = None;
        }

        match next {
            Some(Command::Play(bytes, volume)) => {
                if session.is_none() {
                    let mut handle = match DeviceSinkBuilder::open_default_sink() {
                        Ok(handle) => handle,
                        Err(e) => {
                            tracing::warn!(%e, "no default audio output device");
                            continue;
                        }
                    };
                    // Avoid logging a message every time a short utterance
                    // closes its sink.
                    handle.log_on_drop(false);
                    let player = Player::connect_new(handle.mixer());
                    session = Some(AudioSession { player, _sink: handle });
                }
                let decoder = match Decoder::try_from(Cursor::new(bytes)) {
                    Ok(decoder) => decoder,
                    Err(e) => {
                        tracing::warn!(%e, "cannot decode audio resource");
                        continue;
                    }
                };
                let Some(session) = session.as_ref() else { continue; };
                session.player.clear();
                session.player.set_volume(volume.clamp(0.0, 1.0));
                session.player.append(decoder);
                session.player.play();
            }
            Some(Command::Stop) => {
                // Drop the player and sink together to terminate playback and
                // release the OS audio stream immediately.
                session = None;
            }
            None => {}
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
