//! Ultralight host: platform callbacks, CPU surface painting, event bridge.
//!
//! `!Send + !Sync`: `ULRenderer` / `ULView` are opaque C pointers that must
//! stay on the UI thread. The `Sdk` loader is invoked lazily on first popup.

mod bridge;
mod paint;
mod platform;
mod renderer;

pub use renderer::{UlConfig, UlHost};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("ultralight SDK: {0}")]
    Sdk(#[from] ultralight2_sys::Error),
    #[error("host state: {0}")]
    State(&'static str),
}

pub type Result<T> = std::result::Result<T, Error>;
