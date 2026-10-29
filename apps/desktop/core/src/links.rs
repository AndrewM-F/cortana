//! Commands that open links and files outside Cortana: the project page, the
//! owner-only secret file, and validated external or local source links.

use std::{
    fs,
    path::{Path, PathBuf},
};

use url::Url;

use crate::settings;

const PROJECT_URL: &str = "https://github.com/adea-ai/cortana";

pub fn open_project() -> Result<(), String> {
    open::that(PROJECT_URL).map_err(|error| format!("open Cortana project page: {error}"))
}

/// Open the configured secret file in the user's editor and record the open
/// (never the contents) in the desktop audit log.
pub fn open_secret_file(config_path: &Path) -> Result<(), String> {
    let path = settings::load_at(config_path)?.secret_file_path;
    if !Path::new(&path).is_file() {
        return Err("secret file is unavailable".into());
    }
    open::that_detached(&path).map_err(|error| format!("open secret file: {error}"))?;
    let event = serde_json::json!({
        "at_unix_seconds": crate::unix_now(),
        "event": "desktop.secret_file.opened",
        "secret_values_recorded": false,
    });
    let _ = settings::append_audit_event(config_path, &event);
    Ok(())
}

/// Open a validated link. A `file:` link must stay inside a configured
/// filesystem source root.
pub fn open_url(config_path: &Path, url: &str) -> Result<(), String> {
    validate_external_url(url)?;
    let parsed = Url::parse(url).map_err(|error| format!("invalid URL: {error}"))?;
    if parsed.scheme() == "file" {
        let target = configured_file_target(config_path, &parsed)?;
        return open::that_detached(target).map_err(|error| format!("open local source: {error}"));
    }
    open::that_detached(url).map_err(|error| format!("open external URL: {error}"))
}

fn validate_external_url(url: &str) -> Result<(), String> {
    let parsed = Url::parse(url).map_err(|error| format!("invalid URL: {error}"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("external links must not contain embedded credentials".into());
    }
    match parsed.scheme() {
        "http" | "https" => Ok(()),
        "mailto" => Ok(()),
        "slack" => validate_slack_url(&parsed),
        "notes" => validate_notes_url(&parsed),
        "buzz" => validate_buzz_url(&parsed),
        "file" => {
            if parsed
                .host_str()
                .is_some_and(|host| !host.is_empty() && host != "localhost")
            {
                return Err("file links must be local paths".into());
            }
            if parsed.query().is_some() || parsed.fragment().is_some() {
                return Err("file links must not contain query or fragment data".into());
            }
            parsed
                .to_file_path()
                .map_err(|_| "file links must contain an absolute local path".to_string())?;
            Ok(())
        }
        _ => Err(format!("unsupported URL scheme: {}", parsed.scheme())),
    }
}

fn validate_slack_url(url: &Url) -> Result<(), String> {
    if url.host_str() != Some("channel") || !url.path().is_empty() || url.fragment().is_some() {
        return Err("Slack links must target a channel deep link".into());
    }
    let mut team = None;
    let mut channel = None;
    let mut message = None;
    for (key, value) in url.query_pairs() {
        let slot = match key.as_ref() {
            "team" => &mut team,
            "id" => &mut channel,
            "message" => &mut message,
            _ => return Err("Slack links contain unsupported query data".into()),
        };
        if slot.replace(value.into_owned()).is_some() {
            return Err("Slack links must not repeat query fields".into());
        }
    }
    let channel = channel.ok_or_else(|| "Slack links must include a channel id".to_string())?;
    if !valid_slack_identifier(&channel) {
        return Err("Slack links contain an invalid channel id".into());
    }
    let message =
        message.ok_or_else(|| "Slack links must include a message timestamp".to_string())?;
    if !valid_slack_timestamp(&message) {
        return Err("Slack links contain an invalid message timestamp".into());
    }
    if team
        .as_deref()
        .is_some_and(|value| !value.is_empty() && !valid_slack_identifier(value))
    {
        return Err("Slack links contain an invalid team id".into());
    }
    Ok(())
}

fn validate_notes_url(url: &Url) -> Result<(), String> {
    if url
        .host_str()
        .is_none_or(|host| !host.eq_ignore_ascii_case("shownote"))
        || !url.path().is_empty()
        || url.fragment().is_some()
    {
        return Err("Apple Notes links must target a note deep link".into());
    }
    let mut identifier = None;
    for (key, value) in url.query_pairs() {
        if key != "identifier" || identifier.replace(value.into_owned()).is_some() {
            return Err("Apple Notes links contain unsupported query data".into());
        }
    }
    let identifier =
        identifier.ok_or_else(|| "Apple Notes links must include a note identifier".to_string())?;
    validate_custom_link_value(&identifier, 1024, true)
        .then_some(())
        .ok_or_else(|| "Apple Notes links contain an invalid note identifier".into())
}

fn validate_buzz_url(url: &Url) -> Result<(), String> {
    if url
        .host_str()
        .is_none_or(|host| !host.eq_ignore_ascii_case("persona"))
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("Buzz links must target a persona deep link".into());
    }
    if contains_forbidden_encoded_path_byte(url.path()) {
        return Err("Buzz links contain an invalid encoded path segment".into());
    }
    let segments = url
        .path_segments()
        .ok_or_else(|| "Buzz links must contain persona path segments".to_string())?
        .collect::<Vec<_>>();
    if segments.len() != 2
        || segments
            .iter()
            .any(|segment| !validate_custom_link_value(segment, 256, false))
    {
        return Err("Buzz links contain invalid persona data".into());
    }
    Ok(())
}

fn contains_forbidden_encoded_path_byte(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            index += 1;
            continue;
        }
        if index + 2 >= bytes.len() {
            return true;
        }
        let Some(high) = (bytes[index + 1] as char).to_digit(16) else {
            return true;
        };
        let Some(low) = (bytes[index + 2] as char).to_digit(16) else {
            return true;
        };
        let decoded = (high * 16 + low) as u8;
        if decoded == b'/' || decoded == b'\\' || decoded < 0x20 || decoded == 0x7f {
            return true;
        }
        index += 3;
    }
    false
}

fn validate_custom_link_value(value: &str, maximum_length: usize, allow_slash: bool) -> bool {
    !value.is_empty()
        && value.len() <= maximum_length
        && (allow_slash || !value.contains('/'))
        && !value.chars().any(|character| character.is_control())
}

fn valid_slack_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn valid_slack_timestamp(value: &str) -> bool {
    if value.is_empty() || value.len() > 64 {
        return false;
    }
    if let Some((whole, fraction)) = value.split_once('.') {
        !whole.is_empty()
            && !fraction.is_empty()
            && whole.bytes().all(|byte| byte.is_ascii_digit())
            && fraction.bytes().all(|byte| byte.is_ascii_digit())
    } else {
        value.bytes().all(|byte| byte.is_ascii_digit())
    }
}

fn configured_file_target(config_path: &Path, url: &Url) -> Result<PathBuf, String> {
    let target = url
        .to_file_path()
        .map_err(|_| "file links must contain an absolute local path".to_string())?;
    let target =
        fs::canonicalize(&target).map_err(|error| format!("resolve local source path: {error}"))?;
    let settings = settings::load_at(config_path)?;
    let roots = settings
        .sources
        .iter()
        .filter(|source| source.kind == "filesystem")
        .filter_map(|source| source.root.as_deref())
        .map(Path::new)
        .filter_map(|root| fs::canonicalize(root).ok())
        .collect::<Vec<_>>();
    if is_within_filesystem_root(&target, &roots) {
        return Ok(target);
    }
    Err("local source links must stay inside a configured filesystem source root".into())
}

fn is_within_filesystem_root(target: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| target.starts_with(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_external_url_schemes_for_open_bridge() {
        assert!(validate_external_url("https://example.com").is_ok());
        assert!(validate_external_url("http://127.0.0.1").is_ok());
        assert!(validate_external_url("https://user:password@example.com").is_err());
        assert!(validate_external_url("mailto:help@example.com").is_ok());
        assert!(validate_external_url("mailto://user:password@example.com").is_err());
        assert!(
            validate_external_url("slack://channel?team=&id=C123ABC&message=1712345678.000100")
                .is_ok()
        );
        assert!(validate_external_url("slack://channel?id=C123ABC").is_err());
        assert!(validate_external_url("slack://channel?id=C123ABC&message=1&message=2").is_err());
        assert!(
            validate_external_url(
                "slack://channel?id=C123ABC&message=1&redirect=https://evil.example"
            )
            .is_err()
        );
        assert!(validate_external_url("slack://channel?id=C123ABC&message=.").is_err());
        assert!(
            validate_external_url("notes://showNote?identifier=x-coredata%3A%2F%2Fnote-1").is_ok()
        );
        assert!(validate_external_url("notes://showNote?identifier=").is_err());
        assert!(validate_external_url("notes://showNote?identifier=x&extra=1").is_err());
        assert!(validate_external_url("buzz://persona/npub123/session%3A1").is_ok());
        assert!(validate_external_url("buzz://persona/npub123/session/extra").is_err());
        assert!(validate_external_url("buzz://persona/npub123/").is_err());
        assert!(validate_external_url("buzz://persona/npub%2F123/session").is_err());
        assert!(validate_external_url("buzz://persona/npub%00/session").is_err());
        assert!(validate_external_url("file:///tmp/cv.pdf").is_ok());
        assert!(validate_external_url("file://user@localhost/tmp/cv.pdf").is_err());
        assert!(validate_external_url("file://remote.example/cv.pdf").is_err());
        assert!(validate_external_url("file:///tmp/cv.pdf?download=1").is_err());
        assert!(validate_external_url("ftp://example.com").is_err());
        assert!(validate_external_url("javascript:alert(1)").is_err());
    }

    #[test]
    fn local_file_targets_are_contained_by_configured_roots() {
        let temp = tempfile::tempdir().expect("temp directory");
        let root = temp.path().join("source");
        let outside = temp.path().join("outside.txt");
        std::fs::create_dir_all(&root).expect("source root");
        let inside = root.join("note.md");
        std::fs::write(&inside, "note").expect("inside file");
        std::fs::write(&outside, "private").expect("outside file");
        let roots = vec![fs::canonicalize(&root).expect("canonical root")];
        assert!(is_within_filesystem_root(
            &fs::canonicalize(&inside).expect("canonical inside"),
            &roots
        ));
        assert!(!is_within_filesystem_root(
            &fs::canonicalize(&outside).expect("canonical outside"),
            &roots
        ));
    }
}
