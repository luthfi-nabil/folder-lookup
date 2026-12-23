//! The platform-neutral core. Paths are `Path`/`PathBuf` throughout; nothing here
//! assumes `\`, drive letters or a case-insensitive file system.

pub mod compare;
pub mod contract;
pub mod drives;
pub mod export;
pub mod fake;
pub mod health;
pub mod history;
pub mod modes;
pub mod open_location;
pub mod paths;
pub mod query;
pub mod queue;
pub mod restart_state;
pub mod scan_full;
pub mod scope;
pub mod settings;
pub mod source;
pub mod tree;

#[cfg(test)]
pub(crate) mod testutil;
