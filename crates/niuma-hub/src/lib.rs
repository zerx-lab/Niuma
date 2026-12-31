//! The Worker's API for the daemon and the app. See `docs/architecture.md`.

mod api;
mod error;
mod proxy;
mod release;
mod stream;
#[cfg(test)]
mod tests;

pub use api::*;
pub use error::{Error, Result};
pub use release::{Asset, Release, Releases, newer};
pub use stream::{HostStream, OwnerStream, StreamEvent, host_stream, owner_stream};
