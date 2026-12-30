//! What the daemon, the hub client and the app share: the wire types, the
//! files of the data folder and the rules that need no I/O. See
//! `docs/architecture.md`.

pub mod autonomy;
pub mod doc;
pub mod gates;
pub mod model;
pub mod rest;
pub mod schedule;
pub mod store;

pub use model::*;
