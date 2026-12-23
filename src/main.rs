//! Program entry for Folder Lookup. Owned by the Frontend Developer (task F1).
//!
//! Everything about the window lives in `ui`. The core is reached only through
//! `folder_lookup::core::contract`.

// A Windows release build is a window program: no console behind it.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod ui;

use folder_lookup::core::restart_state;

fn main() -> iced::Result {
    // Set when the app restarted itself as administrator: the start screen comes back.
    ui::run(restart_state::from_process_args())
}
