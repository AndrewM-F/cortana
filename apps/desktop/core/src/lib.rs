//! Shell-independent Cortana desktop logic.
//!
//! The Tauri shell (`apps/desktop/src-tauri`) wraps these functions in
//! `#[tauri::command]`s; the Electrobun shell reaches the same functions
//! through the `cortana-desktop-bridge` stdio process ([`bridge`]). Command
//! groups move here from the Tauri crate one at a time, keeping the Tauri
//! commands as thin wrappers so both shells share one tested implementation.

pub mod autostart;
pub mod backups;
pub mod bridge;
pub mod cli;
pub mod info;
pub mod installer;
pub mod links;
pub mod provider_models;
pub mod readiness;
pub mod runtime;
pub mod save_targets;
pub mod schedule;
pub mod secure_storage;
pub mod services;
pub mod settings;
pub mod source_jobs;
pub mod tools;
pub mod vault_exports;

/// Seconds since the Unix epoch; 0 if the clock is before the epoch.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
