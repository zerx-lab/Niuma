//! A client of the Agent Client Protocol, v1 and v2, over stdio. See
//! `docs/architecture.md`.

mod agent;
pub mod catalog;
pub mod install;
mod v1;
mod v2;

pub use agent::*;
