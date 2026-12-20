//! Folder Lookup: a read-only tool that reports how much space folders and files use.
//!
//! * `core` holds the scanning, results and comparison logic. It never depends on the UI.
//! * `platform` holds every operating-system specific call, behind one trait.
//!
//! The UI (Iced) reaches the core only through `core::contract`.

pub mod core;
pub mod platform;
