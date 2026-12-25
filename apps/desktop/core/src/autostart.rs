//! Start at login, through the OS's per-user mechanism: a LaunchAgent on
//! macOS, the `Run` registry key on Windows and an XDG autostart entry on
//! Linux, registered under the name the host passes.

use std::path::{Path, PathBuf};

use auto_launch::{AutoLaunch, AutoLaunchBuilder};
use serde_json::json;

use crate::{settings, unix_now};

/// One shell's start-at-login entry.
#[derive(Debug, Clone)]
pub struct Autostart {
    launcher: AutoLaunch,
    executable: PathBuf,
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
        let command = executable
            .to_str()
            .map(login_command)
            .ok_or_else(|| "the Desktop executable path is not valid UTF-8".to_string())?;
        let launcher = AutoLaunchBuilder::new()
            .set_app_name(name)
            .set_app_path(&command)
            .set_use_launch_agent(true)
            .build()
            .map_err(|error| format!("configure Desktop start at login: {error}"))?;
        Ok(Self {
            launcher,
            executable: executable.to_path_buf(),
        })
    }

    /// Whether the entry is registered; an unreadable entry counts as off.
    pub fn is_enabled(&self) -> bool {
        self.launcher.is_enabled().unwrap_or(false)
    }

    /// Register or remove the entry, record the change in the audit log
    /// beside `config_path`, and report whether it is now registered.
    pub fn set(&self, config_path: &Path, enabled: bool) -> Result<bool, String> {
        if enabled {
            #[cfg(target_os = "linux")]
            linux::ensure_startable(&self.executable)?;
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

    /// Point a registered entry at this app when the AppImage it starts is
    /// gone: moved, replaced by a newer download, or recorded by a release that
    /// wrote down its temporary mount. Any other entry stays as it is. Returns
    /// whether the entry changed.
    pub fn repair(&self) -> Result<bool, String> {
        #[cfg(target_os = "linux")]
        if let Some(home) = std::env::home_dir() {
            // Where auto-launch keeps it.
            let entry = home
                .join(".config/autostart")
                .join(format!("{}.desktop", self.launcher.get_app_name()));
            if linux::is_stale(&entry, &self.executable) {
                self.launcher
                    .enable()
                    .map_err(|error| format!("update Desktop at login: {error}"))?;
                return Ok(true);
            }
        }
        Ok(false)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;

    /// Whether `path` is in an image that is unmounted, or a folder that is
    /// deleted, when an AppImage quits.
    fn is_temporary_mount(path: &Path) -> bool {
        path.components().any(|part| {
            let part = part.as_os_str().to_string_lossy();
            part.starts_with(".mount_") || part.starts_with("appimage_extracted_")
        })
    }

    pub(super) fn ensure_startable(executable: &Path) -> Result<(), String> {
        if is_temporary_mount(executable) {
            return Err(
                "start at login needs the AppImage file, and this copy of Cortana does not know \
                 where that is; start the AppImage itself and try again"
                    .into(),
            );
        }
        if !executable.is_file() {
            return Err(format!(
                "{} was moved or deleted; start Cortana from its new place and try again",
                executable.display()
            ));
        }
        Ok(())
    }

    /// Whether `entry` starts an AppImage that is gone, and `executable` can
    /// take its place.
    pub(super) fn is_stale(entry: &Path, executable: &Path) -> bool {
        let Some(recorded) = std::fs::read_to_string(entry).ok().and_then(|body| {
            let command = body.lines().find_map(|line| line.strip_prefix("Exec="))?;
            recorded_program(command.trim_end())
        }) else {
            return false;
        };
        let was_appimage = is_temporary_mount(&recorded)
            || recorded
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("appimage"));
        was_appimage
            && matches!(recorded.try_exists(), Ok(false))
            && ensure_startable(executable).is_ok()
    }

    /// The program in a command [`login_command`] wrote; `None` for any other
    /// command, such as one with arguments somebody added.
    pub(super) fn recorded_program(command: &str) -> Option<PathBuf> {
        let program = match command.strip_prefix('"') {
            None => command.to_string(),
            Some(quoted) => {
                let mut characters = quoted.strip_suffix('"')?.chars();
                let mut program = String::new();
                while let Some(character) = characters.next() {
                    program.push(match character {
                        '%' => characters.next()?,
                        '\\' => {
                            characters.next()?;
                            match characters.next()? {
                                '\\' => characters.next()?,
                                escaped => escaped,
                            }
                        }
                        _ => character,
                    });
                }
                program
            }
        };
        let path = PathBuf::from(&program);
        (path.is_absolute() && login_command(&program) == command).then_some(path)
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

    #[cfg(target_os = "linux")]
    #[test]
    fn login_commands_read_back_unless_somebody_changed_them() {
        for path in [
            "/opt/cortana/Cortana",
            "/home/zoé/My Apps/Cortana (1).AppImage",
            "/opt/100%/a$b/`c`/\"d\"/e\\f",
        ] {
            assert_eq!(
                linux::recorded_program(&login_command(path)),
                Some(path.into())
            );
        }
        for command in [
            "/opt/Cortana.AppImage --hidden",
            "\"/opt/My Apps/Cortana.AppImage\" --hidden",
            "Cortana.AppImage",
            "\"/opt/unclosed",
            "\"",
            "",
        ] {
            assert_eq!(linux::recorded_program(command), None, "{command:?}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_an_entry_of_a_gone_appimage_is_stale() {
        let directory = tempfile::tempdir().expect("tempdir");
        let entry = directory.path().join("cortana.desktop");
        let old = directory.path().join("Cortana 1.AppImage");
        let new = directory.path().join("Cortana 2.AppImage");
        std::fs::write(&new, "").expect("image");
        let recorded = |command: &str| {
            std::fs::write(&entry, format!("[Desktop Entry]\nExec={command} \n")).expect("entry");
            linux::is_stale(&entry, &new)
        };
        let old_command = login_command(old.to_str().expect("path"));

        assert!(!linux::is_stale(&entry, &new), "not registered");
        assert!(recorded(&old_command));
        assert!(recorded("/tmp/.mount_CortanAbc/usr/bin/launcher"));
        assert!(!recorded(&format!("{old_command} --hidden")));
        assert!(!recorded("/usr/lib/cortana-desktop/bin/launcher"));
        std::fs::write(&old, "").expect("image");
        assert!(!recorded(&old_command), "the other AppImage is still there");

        // Nothing better to offer.
        std::fs::remove_file(&old).expect("remove");
        std::fs::remove_file(&new).expect("remove");
        assert!(!recorded(&old_command));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_entry_that_could_not_start_anything_is_refused() {
        let directory = tempfile::tempdir().expect("tempdir");
        let config = directory.path().join("config.toml");
        for (path, reason) in [
            (directory.path().join("gone.AppImage"), "moved or deleted"),
            (
                "/tmp/.mount_CortanAbc/usr/bin/launcher".into(),
                "start the AppImage itself",
            ),
        ] {
            let entry =
                Autostart::new("cortana-desktop-core-test-entry", &path).expect("configure");
            let error = entry.set(&config, true).expect_err("refused");
            assert!(error.contains(reason), "{error}");
            assert!(!entry.is_enabled());
        }
        assert!(!config.exists());
    }
}
