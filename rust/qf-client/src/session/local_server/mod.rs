//! Managed local qf-server process support for the game client.
//!
//! Build discovery, process ownership, startup, and lifecycle APIs live in focused child modules.

pub mod build;
pub mod lifecycle;
pub(crate) mod process;
pub mod startup;
pub mod types;

#[cfg(test)]
mod tests;
