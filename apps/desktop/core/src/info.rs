//! Desktop identity reported to the renderer.

use serde::Serialize;

/// The fixed loopback origin of the local Cortana runtime.
pub const BACKEND_ORIGIN: &str = "http://127.0.0.1:7331";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DesktopInfo {
    pub desktop_version: String,
    pub backend_origin: &'static str,
    pub autostart_enabled: bool,
    pub platform: &'static str,
}

/// Build the `desktop_info` reply. The shell supplies what only it knows:
/// its own release version and whether it is registered to start at login.
pub fn desktop_info(desktop_version: impl Into<String>, autostart_enabled: bool) -> DesktopInfo {
    DesktopInfo {
        desktop_version: desktop_version.into(),
        backend_origin: BACKEND_ORIGIN,
        autostart_enabled,
        platform: std::env::consts::OS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_info_reports_the_shell_version_and_fixed_runtime_origin() {
        let info = desktop_info("1.2.3", true);
        assert_eq!(info.desktop_version, "1.2.3");
        assert_eq!(info.backend_origin, "http://127.0.0.1:7331");
        assert!(info.autostart_enabled);
        assert_eq!(info.platform, std::env::consts::OS);
        let value = serde_json::to_value(&info).expect("serialize");
        assert_eq!(
            value.as_object().map(|object| object.len()),
            Some(4),
            "the renderer contract has exactly four fields: {value}"
        );
    }
}
