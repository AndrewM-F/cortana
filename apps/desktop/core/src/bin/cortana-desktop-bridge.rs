//! Stdio bridge for the desktop host. See `cortana_desktop_core::bridge`.
//!
//! Usage: `cortana-desktop-bridge --desktop-version <semver> --cortana-cli <path>
//! --connector-workspace <path> --autostart-name <name> --app-launcher <path>`,
//! flags in any order.

use std::{io, path::PathBuf, process::ExitCode};

use cortana_desktop_core::{
    autostart::Autostart,
    bridge::{self, BridgeContext},
    cli::CortanaCli,
    runtime::BackendClient,
    settings, tools,
};

const USAGE: &str = "usage: cortana-desktop-bridge --desktop-version <version> \
--cortana-cli <absolute path> --connector-workspace <absolute path> \
--autostart-name <name> --app-launcher <absolute path>";

#[derive(Debug, PartialEq, Eq)]
struct Arguments {
    desktop_version: String,
    /// The bundled `cortana` runtime.
    cortana_cli: PathBuf,
    /// The bundled connector workspace the installer installs from.
    connector_workspace: PathBuf,
    /// The host's own start-at-login entry name.
    autostart_name: String,
    /// What start at login launches: the host app's launcher.
    app_launcher: PathBuf,
}

fn main() -> ExitCode {
    let arguments = match parse_arguments(std::env::args().skip(1)) {
        Ok(arguments) => arguments,
        Err(error) => return usage_error(&error),
    };
    let autostart = match Autostart::new(&arguments.autostart_name, &arguments.app_launcher) {
        Ok(autostart) => autostart,
        Err(error) => return usage_error(&error),
    };
    if let Err(error) = autostart.repair() {
        eprintln!("cortana-desktop-bridge: {error}");
    }
    let config_path = settings::default_config_path();
    // Keep serving without the credential (no keyring, unreadable settings):
    // exiting would only make the host restart the bridge until it gives up,
    // and the person would never see the reason, which readiness reports.
    let owner_error = settings::ensure_desktop_owner_auth(&config_path)
        .inspect_err(|error| {
            eprintln!("cortana-desktop-bridge: configure the Desktop owner credential: {error}");
        })
        .err();
    let backend = match BackendClient::new(config_path.clone()) {
        Ok(backend) => backend,
        Err(error) => {
            eprintln!("cortana-desktop-bridge: build the Cortana runtime client: {error}");
            return ExitCode::FAILURE;
        }
    };
    let context = BridgeContext {
        desktop_version: arguments.desktop_version,
        config_path,
        owner_error,
        backend,
        cli: CortanaCli::new(arguments.cortana_cli),
        // A build without the workspace still serves everything else; the
        // connector installer then reports it missing.
        connector_workspace: tools::connector_workspace([arguments.connector_workspace]).ok(),
        autostart,
        vault_exports: Default::default(),
        installer: Default::default(),
        source_jobs: Default::default(),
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

fn usage_error(error: &str) -> ExitCode {
    eprintln!("cortana-desktop-bridge: {error}\n{USAGE}");
    ExitCode::from(2)
}

/// Each flag exactly once, in any order.
fn parse_arguments(mut arguments: impl Iterator<Item = String>) -> Result<Arguments, String> {
    const FLAGS: [&str; 5] = [
        "--desktop-version",
        "--cortana-cli",
        "--connector-workspace",
        "--autostart-name",
        "--app-launcher",
    ];
    let mut values: [Option<String>; 5] = Default::default();
    while let Some(flag) = arguments.next() {
        let index = FLAGS
            .iter()
            .position(|known| *known == flag)
            .ok_or_else(|| format!("unknown argument {flag:?}"))?;
        let value = arguments
            .next()
            .ok_or_else(|| format!("{flag} needs a value"))?;
        if values[index].replace(value).is_some() {
            return Err(format!("{flag} was given twice"));
        }
    }
    let [
        desktop_version,
        cortana_cli,
        connector_workspace,
        autostart_name,
        app_launcher,
    ] = values;
    let required = |value: Option<String>, flag: &str| {
        value.ok_or_else(|| format!("expected a {flag} argument"))
    };
    let absolute = |value: String, flag: &str| {
        let path = PathBuf::from(value);
        if path.is_absolute() {
            Ok(path)
        } else {
            Err(format!("the {flag} path must be absolute"))
        }
    };
    let desktop_version = required(desktop_version, FLAGS[0])?;
    if !valid_version(&desktop_version) {
        return Err("invalid desktop version".into());
    }
    Ok(Arguments {
        desktop_version,
        cortana_cli: absolute(required(cortana_cli, FLAGS[1])?, FLAGS[1])?,
        connector_workspace: absolute(required(connector_workspace, FLAGS[2])?, FLAGS[2])?,
        autostart_name: required(autostart_name, FLAGS[3])?,
        app_launcher: absolute(required(app_launcher, FLAGS[4])?, FLAGS[4])?,
    })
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

    const CLI: &str = if cfg!(windows) {
        r"C:\Cortana\cortana.exe"
    } else {
        "/app/sidecars/cortana"
    };
    const CONNECTORS: &str = if cfg!(windows) {
        r"C:\Cortana\cortana-connectors"
    } else {
        "/app/cortana-connectors"
    };
    const LAUNCHER: &str = if cfg!(windows) {
        r"C:\Cortana\launcher.exe"
    } else {
        "/app/bin/launcher"
    };

    fn parse(arguments: &[&str]) -> Result<Arguments, String> {
        parse_arguments(arguments.iter().map(|argument| argument.to_string()))
    }

    fn with_version(version: &str) -> Vec<&str> {
        vec![
            "--desktop-version",
            version,
            "--cortana-cli",
            CLI,
            "--connector-workspace",
            CONNECTORS,
            "--autostart-name",
            "cortana-desktop-electrobun",
            "--app-launcher",
            LAUNCHER,
        ]
    }

    #[test]
    fn requires_every_flag_once_with_a_valid_version_and_absolute_paths() {
        let expected = |version: &str| {
            Ok(Arguments {
                desktop_version: version.into(),
                cortana_cli: PathBuf::from(CLI),
                connector_workspace: PathBuf::from(CONNECTORS),
                autostart_name: "cortana-desktop-electrobun".into(),
                app_launcher: PathBuf::from(LAUNCHER),
            })
        };
        assert_eq!(parse(&with_version("0.1.0")), expected("0.1.0"));
        let mut reordered = with_version("0.1.0-dev.3");
        reordered.rotate_left(2);
        assert_eq!(parse(&reordered), expected("0.1.0-dev.3"));
        assert!(parse(&[]).is_err());
        assert!(parse(&with_version("0.1.0")[..8]).is_err(), "missing flag");
        assert!(parse(&with_version("0.1.0")[..9]).is_err(), "missing value");
        let mut twice = with_version("0.1.0");
        twice.extend(["--cortana-cli", CLI]);
        assert!(parse(&twice).is_err());
        let mut unknown = with_version("0.1.0");
        unknown[0] = "--version";
        assert!(parse(&unknown).is_err());
        let mut relative = with_version("0.1.0");
        relative[3] = "cortana";
        assert!(parse(&relative).is_err());
        for invalid in [
            "1.2",
            "1.2.x",
            "1.2.3-",
            "1.2.3-a b",
            "1..3",
            &"9".repeat(65),
        ] {
            assert!(parse(&with_version(invalid)).is_err(), "{invalid}");
        }
    }
}
