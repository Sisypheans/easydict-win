//! Ultralight host: platform callbacks, CPU surface painting, event bridge.
//!
//! `!Send + !Sync`: `ULRenderer` / `ULView` are opaque C pointers that must
//! stay on the UI thread. The `Sdk` loader is invoked lazily on first popup
//! (idle warm-up) and the resulting host lives for the process lifetime.

mod bridge;
mod dib_surface;
mod paint;
mod platform;
mod renderer;

pub use bridge::{set_wake_hook, subscribe_selections, subscribe_sounds, subscribe_urls};
pub use platform::{ResourceBacking, set_resource_backing};
pub use renderer::{UlConfig, UlHost};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("ultralight SDK: {0}")]
    Sdk(#[from] ultralight2_sys::Error),
    #[error("host state: {0}")]
    State(&'static str),
}

pub type Result<T> = std::result::Result<T, Error>;
