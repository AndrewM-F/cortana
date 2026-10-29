//! Where the desktop shells save files for the user.
//!
//! Neither shell shows a save dialog (Electrobun has none): the user picks a
//! folder and Cortana names the file. Names are deterministic: a fixed stem,
//! the UTC date for snapshots (`cortana-settings-2026-10-29.json`), and a
//! numeric suffix (`-2`, `-3`, ...) when that name is taken, so a save never
//! replaces an existing file.

use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
};

/// Largest numeric suffix tried before giving up on a folder.
const MAX_SUFFIX: u32 = 999;

/// The `desktop_path_pick` kinds that choose where to write a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveKind {
    GoogleToken,
    GithubToken,
    DiscordToken,
    SlackToken,
    SettingsExport,
    BackupExport,
}

impl SaveKind {
    pub fn parse(kind: &str) -> Option<Self> {
        Some(match kind {
            "google-token" => Self::GoogleToken,
            "github-token" => Self::GithubToken,
            "discord-token" => Self::DiscordToken,
            "slack-token" => Self::SlackToken,
            "settings-export" => Self::SettingsExport,
            "backup-export" => Self::BackupExport,
            _ => return None,
        })
    }

    /// File stem, extension, and whether the name carries the date. Token
    /// files are configuration a connector keeps using, so they are undated;
    /// exports and backups are point-in-time snapshots.
    fn name(self) -> (&'static str, &'static str, bool) {
        match self {
            Self::GoogleToken => ("cortana-google-token", "json", false),
            Self::GithubToken => ("cortana-github-token", "json", false),
            Self::DiscordToken => ("cortana-discord-rpc-token", "json", false),
            Self::SlackToken => ("cortana-slack-token", "json", false),
            Self::SettingsExport => ("cortana-settings", "json", true),
            Self::BackupExport => ("cortana-backup", "sqlite3", true),
        }
    }
}

/// A path in `folder` for `kind` that does not exist yet.
pub fn save_path(folder: &Path, kind: SaveKind) -> Result<PathBuf, String> {
    save_path_on(folder, kind, &utc_date(crate::unix_now()))
}

fn save_path_on(folder: &Path, kind: SaveKind, date: &str) -> Result<PathBuf, String> {
    if !folder.is_absolute() {
        return Err("save folder must be an absolute path".into());
    }
    if !folder.is_dir() {
        return Err("save folder does not exist".into());
    }
    let (stem, extension, dated) = kind.name();
    let base = if dated {
        format!("{stem}-{date}")
    } else {
        stem.to_string()
    };
    for suffix in 1..=MAX_SUFFIX {
        let name = if suffix == 1 {
            format!("{base}.{extension}")
        } else {
            format!("{base}-{suffix}.{extension}")
        };
        let path = folder.join(name);
        match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(path),
            Err(error) => return Err(format!("inspect save destination: {error}")),
            Ok(_) => {}
        }
    }
    Err(format!(
        "that folder already has {MAX_SUFFIX} files named {base}; choose another folder"
    ))
}

/// `YYYY-MM-DD` for a Unix timestamp, in UTC.
fn utc_date(unix_seconds: u64) -> String {
    // Howard Hinnant's civil-from-days algorithm.
    let days = (unix_seconds / 86_400) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_utc_calendar_days() {
        assert_eq!(utc_date(0), "1970-01-01");
        assert_eq!(utc_date(951_782_400), "2000-02-29");
        assert_eq!(utc_date(1_793_318_399), "2026-10-29");
        assert_eq!(utc_date(1_793_318_400), "2026-10-30");
    }

    #[test]
    fn snapshots_are_dated_and_tokens_are_not() {
        let folder = tempfile::tempdir().expect("folder");
        assert_eq!(
            save_path_on(folder.path(), SaveKind::SettingsExport, "2026-10-29"),
            Ok(folder.path().join("cortana-settings-2026-10-29.json"))
        );
        assert_eq!(
            save_path_on(folder.path(), SaveKind::BackupExport, "2026-10-29"),
            Ok(folder.path().join("cortana-backup-2026-10-29.sqlite3"))
        );
        assert_eq!(
            save_path_on(folder.path(), SaveKind::DiscordToken, "2026-10-29"),
            Ok(folder.path().join("cortana-discord-rpc-token.json"))
        );
    }

    #[test]
    fn an_existing_file_or_link_gets_the_next_free_suffix() {
        let folder = tempfile::tempdir().expect("folder");
        std::fs::write(folder.path().join("cortana-github-token.json"), "{}").expect("write");
        std::fs::create_dir(folder.path().join("cortana-github-token-2.json")).expect("dir");
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            folder.path().join("missing"),
            folder.path().join("cortana-github-token-3.json"),
        )
        .expect("dangling link");
        let expected = if cfg!(unix) { 4 } else { 3 };
        assert_eq!(
            save_path_on(folder.path(), SaveKind::GithubToken, "2026-10-29"),
            Ok(folder
                .path()
                .join(format!("cortana-github-token-{expected}.json")))
        );
    }

    #[test]
    fn the_folder_must_be_an_existing_absolute_directory() {
        let folder = tempfile::tempdir().expect("folder");
        let file = folder.path().join("file");
        std::fs::write(&file, "").expect("write");
        for invalid in [
            Path::new("relative"),
            file.as_path(),
            &folder.path().join("missing"),
        ] {
            assert!(save_path_on(invalid, SaveKind::SlackToken, "2026-10-29").is_err());
        }
    }

    #[test]
    fn only_save_kinds_parse() {
        for kind in [
            "google-token",
            "github-token",
            "discord-token",
            "slack-token",
            "settings-export",
            "backup-export",
        ] {
            assert!(SaveKind::parse(kind).is_some(), "{kind}");
        }
        for kind in ["directory", "settings-import", "backup-import", ""] {
            assert_eq!(SaveKind::parse(kind), None, "{kind}");
        }
    }
}
