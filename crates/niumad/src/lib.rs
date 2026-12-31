//! Niuma's daemon. `docs/architecture.md` says what it does, `docs/daemon.md`
//! which module does it.

pub mod accounts;
pub mod ask;
pub mod brain;
pub mod cli;
pub mod ctx;
pub mod decisions;
pub mod events;
pub mod flows;
pub mod gate;
pub mod github;
pub mod guests;
pub mod home;
pub mod inbox;
pub mod judge;
pub mod look;
pub mod memory;
pub mod queue;
pub mod resources;
pub mod routines;
pub mod run;
pub mod runtimes;
pub mod status;
pub mod sync;
pub mod tasks;
#[cfg(test)]
mod testing;
pub mod tools;
pub mod upkeep;
