//! Shell-independent Cortana desktop logic.
//!
//! The Electrobun shell (`apps/desktop-electrobun`) reaches these functions
//! through the `cortana-desktop-bridge` stdio process ([`bridge`]).

pub mod autostart;
pub mod backups;
pub(crate) mod bootstrap;
pub mod bridge;
pub mod cli;
pub(crate) mod environment;
pub(crate) mod environment_inventory;
pub(crate) mod environment_removal;
pub(crate) mod hardware;
pub mod info;
pub mod installer;
pub mod links;
pub(crate) mod model_activation;
pub(crate) mod model_download;
pub(crate) mod model_license;
pub(crate) mod model_setup;
pub(crate) mod model_verification;
pub(crate) mod native_runtime;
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
