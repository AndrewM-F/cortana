//! Start at login, through the OS's per-user mechanism: a LaunchAgent on
//! macOS, the `Run` registry key on Windows and an XDG autostart entry on
//! Linux, registered under the name the host passes.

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
            .set_app_path(&login_command(executable))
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

/// The executable as the login entry needs it written. A Linux desktop entry
/// holds a command line, so a path with spaces or other reserved characters
/// must be quoted or the session splits it and starts nothing.
#[cfg(target_os = "linux")]
fn login_command(executable: &str) -> String {
    let plain = |character: char| {
        !character.is_ascii()
            || character.is_ascii_alphanumeric()
            || matches!(character, '/' | '.' | '-' | '_' | '+' | ',' | ':' | '@')
    };
    if executable.chars().all(plain) {
        return executable.to_string();
    }
    let mut command = String::from("\"");
    for character in executable.chars() {
        match character {
            '%' => command.push_str("%%"),
            // Escaped once for the argument, and that backslash once more for
            // the entry's string value.
            '"' | '`' | '$' => {
                command.push_str("\\\\");
                command.push(character);
            }
            '\\' => command.push_str("\\\\\\\\"),
            _ => command.push(character),
        }
    }
    command.push('"');
    command
}

#[cfg(not(target_os = "linux"))]
fn login_command(executable: &str) -> String {
    executable.to_string()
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

    #[cfg(target_os = "linux")]
    #[test]
    fn login_entries_quote_paths_the_desktop_entry_format_would_split() {
        let exec = |path: &str| {
            Autostart::new("cortana-desktop-core-test-entry", Path::new(path))
                .expect("configure")
                .launcher
                .get_app_path()
                .to_string()
        };
        assert_eq!(exec("/opt/cortana/Cortana"), "/opt/cortana/Cortana");
        assert_eq!(
            exec("/home/zoé/My Apps/Cortana (1).AppImage"),
            "\"/home/zoé/My Apps/Cortana (1).AppImage\""
        );
        assert_eq!(exec("/opt/100%/Cortana"), "\"/opt/100%%/Cortana\"");
        assert_eq!(exec("/opt/a$b/Cortana"), r#""/opt/a\\$b/Cortana""#);
    }
}
