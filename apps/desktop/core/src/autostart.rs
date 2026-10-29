//! Start at login, through the OS's per-user mechanism: a LaunchAgent on
//! macOS, the `Run` registry key on Windows and an XDG autostart entry on
//! Linux. Each shell registers under its own name, so the Tauri and
//! Electrobun shells never overwrite each other's entry.

use std::path::Path;

use auto_launch::{AutoLaunch, AutoLaunchBuilder};
use serde_json::json;

use crate::{settings, unix_now};

/// One shell's start-at-login entry.
#[derive(Debug, Clone)]
pub struct Autostart {
    launcher: AutoLaunch,
}

impl Autostart {
    /// The entry `name` that starts `executable` (the app's own binary, or
    /// the AppImage on Linux) with no arguments.
    pub fn new(name: &str, executable: &Path) -> Result<Self, String> {
        if name.is_empty()
            || name.len() > 64
            || !name.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b' ' | b'.' | b'-' | b'_')
            })
        {
            return Err("invalid start-at-login entry name".into());
        }
        if !executable.is_absolute() {
            return Err("the start-at-login executable must be an absolute path".into());
        }
        let executable = executable
            .to_str()
            .ok_or_else(|| "the Desktop executable path is not valid UTF-8".to_string())?;
        let launcher = AutoLaunchBuilder::new()
            .set_app_name(name)
            .set_app_path(executable)
            .set_use_launch_agent(true)
            .build()
            .map_err(|error| format!("configure Desktop start at login: {error}"))?;
        Ok(Self { launcher })
    }

    /// Whether the entry is registered; an unreadable entry counts as off.
    pub fn is_enabled(&self) -> bool {
        self.launcher.is_enabled().unwrap_or(false)
    }

    /// Register or remove the entry, record the change in the audit log
    /// beside `config_path`, and report whether it is now registered.
    pub fn set(&self, config_path: &Path, enabled: bool) -> Result<bool, String> {
        if enabled {
            self.launcher
                .enable()
                .map_err(|error| format!("enable Desktop at login: {error}"))?;
        } else {
            self.launcher
                .disable()
                .map_err(|error| format!("disable Desktop at login: {error}"))?;
        }
        let event = json!({
            "at_unix_seconds": unix_now(),
            "event": "desktop.autostart.changed",
            "enabled": enabled,
            "secret_values_recorded": false,
        });
        let _ = settings::append_audit_event(config_path, &event);
        Ok(self.is_enabled())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unregistered_entry_reads_as_off_and_names_are_required() {
        let directory = tempfile::tempdir().expect("tempdir");
        let executable = directory.path().join("Cortana");
        let entry =
            Autostart::new("cortana-desktop-core-test-entry", &executable).expect("configure");
        assert!(!entry.is_enabled());
        for name in ["", "../escape", "line\nbreak"] {
            assert!(Autostart::new(name, &executable).is_err(), "{name:?}");
        }
        assert!(Autostart::new("Cortana", Path::new("Cortana")).is_err());
    }
}
