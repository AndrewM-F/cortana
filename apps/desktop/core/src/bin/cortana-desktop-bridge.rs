//! Stdio bridge for non-Tauri desktop hosts. See `cortana_desktop_core::bridge`.
//!
//! Usage: `cortana-desktop-bridge --desktop-version <semver>`

use std::{io, process::ExitCode};

use cortana_desktop_core::{
    bridge::{self, BridgeContext},
    runtime::BackendClient,
    settings,
};

const USAGE: &str = "usage: cortana-desktop-bridge --desktop-version <version>";

fn main() -> ExitCode {
    let desktop_version = match parse_arguments(std::env::args().skip(1)) {
        Ok(version) => version,
        Err(error) => {
            eprintln!("cortana-desktop-bridge: {error}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let backend = match BackendClient::new() {
        Ok(backend) => backend,
        Err(error) => {
            eprintln!("cortana-desktop-bridge: build the Cortana runtime client: {error}");
            return ExitCode::FAILURE;
        }
    };
    let context = BridgeContext {
        desktop_version,
        config_path: settings::default_config_path(),
        backend,
    };
    match bridge::serve(context, io::stdin().lock(), io::stdout()) {
        Ok(()) => ExitCode::SUCCESS,
        // The host closed stdout: it is gone, so there is nobody to answer.
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cortana-desktop-bridge: {error}");
            ExitCode::FAILURE
        }
    }
}

fn parse_arguments(mut arguments: impl Iterator<Item = String>) -> Result<String, String> {
    let (Some(flag), Some(version), None) = (arguments.next(), arguments.next(), arguments.next())
    else {
        return Err("expected exactly one --desktop-version argument".into());
    };
    if flag != "--desktop-version" {
        return Err(format!("unknown argument {flag:?}"));
    }
    if !valid_version(&version) {
        return Err("invalid desktop version".into());
    }
    Ok(version)
}

/// `MAJOR.MINOR.PATCH` with an optional `-prerelease` of `[0-9A-Za-z.-]`.
fn valid_version(version: &str) -> bool {
    if version.len() > 64 {
        return false;
    }
    let (core, prerelease) = match version.split_once('-') {
        Some((core, prerelease)) => (core, Some(prerelease)),
        None => (version, None),
    };
    let numeric = core.split('.').collect::<Vec<_>>();
    numeric.len() == 3
        && numeric
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        && prerelease.is_none_or(|prerelease| {
            !prerelease.is_empty()
                && prerelease
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(arguments: &[&str]) -> Result<String, String> {
        parse_arguments(arguments.iter().map(|argument| argument.to_string()))
    }

    #[test]
    fn requires_exactly_a_valid_desktop_version() {
        assert_eq!(parse(&["--desktop-version", "0.1.0"]), Ok("0.1.0".into()));
        assert_eq!(
            parse(&["--desktop-version", "0.1.0-dev.3"]),
            Ok("0.1.0-dev.3".into())
        );
        assert!(parse(&[]).is_err());
        assert!(parse(&["--desktop-version"]).is_err());
        assert!(parse(&["--version", "0.1.0"]).is_err());
        assert!(parse(&["--desktop-version", "0.1.0", "extra"]).is_err());
        for invalid in [
            "1.2",
            "1.2.x",
            "1.2.3-",
            "1.2.3-a b",
            "1..3",
            &"9".repeat(65),
        ] {
            assert!(parse(&["--desktop-version", invalid]).is_err(), "{invalid}");
        }
    }
}
