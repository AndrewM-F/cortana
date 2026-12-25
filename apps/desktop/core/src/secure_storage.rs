use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock, mpsc},
    time::{Duration, Instant},
};

use keyring::{Entry, Error as KeyringError};
use zeroize::Zeroizing;

const SERVICE_NAME: &str = "ai.cortana.desktop";
/// Same variable and bounds as the runtime (`cortana_core::auth`): seconds to
/// wait for one keychain call before giving up on an unanswered OS prompt.
const TIMEOUT_ENV: &str = "CORTANA_KEYCHAIN_TIMEOUT_SECONDS";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_TIMEOUT: Duration = Duration::from_secs(300);
/// `native` or `file` overrides where Desktop keeps its generated owner token.
const OWNER_STORAGE_ENV: &str = "CORTANA_DESKTOP_OWNER_TOKEN_STORAGE";
/// How long [`get_cached`] reuses a credential-store read.
const CACHE_TTL: Duration = Duration::from_secs(30);

#[derive(Default)]
struct CachedReads {
    entries: HashMap<String, (Instant, Option<String>)>,
    /// How often an entry was dropped for a write. A read that a write
    /// overlapped may hold the old value and must not be kept.
    writes: u64,
}

type Cache = Mutex<CachedReads>;

/// Recent reads for [`get_cached`]. Writes through this module drop their
/// entry, so only a change made outside this process can be served stale,
/// and then for at most [`CACHE_TTL`].
fn cache() -> std::sync::MutexGuard<'static, CachedReads> {
    static CACHE: OnceLock<Cache> = OnceLock::new();
    CACHE
        .get_or_init(Cache::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// [`get`] for hot paths: every `brain_*` request needs a bearer, and a
/// credential-store read is an IPC round trip to the OS keychain service (on
/// macOS it can take milliseconds), so a recent answer is reused for up to
/// [`CACHE_TTL`]. Errors are not cached.
pub fn get_cached(name: &str) -> Result<Option<String>, String> {
    cached_or(name, || get(name))
}

fn cached_or(
    name: &str,
    read: impl FnOnce() -> Result<Option<String>, String>,
) -> Result<Option<String>, String> {
    let writes = {
        let cache = cache();
        if let Some((read_at, value)) = cache.entries.get(name)
            && read_at.elapsed() < CACHE_TTL
        {
            return Ok(value.clone());
        }
        cache.writes
    };
    let value = read()?;
    let mut cache = cache();
    if cache.writes == writes {
        cache
            .entries
            .insert(name.to_string(), (Instant::now(), value.clone()));
    }
    Ok(value)
}

fn forget_cached(name: &str) {
    let mut cache = cache();
    cache.entries.remove(name);
    cache.writes += 1;
}

/// Held for the length of a write: drops the cached entry before and after it.
struct Write(String);

impl Write {
    fn begin(name: &str) -> Self {
        forget_cached(name);
        Self(name.to_owned())
    }
}

impl Drop for Write {
    fn drop(&mut self) {
        forget_cached(&self.0);
    }
}

/// The native credential-store adapter used only after an explicit Desktop
/// migration. Headless/runtime configurations continue to use their
/// environment or owner-only secret file paths.
pub fn get(name: &str) -> Result<Option<String>, String> {
    let name = name.to_owned();
    bounded("read", timeout(), move || {
        let entry = entry(&name)?;
        match entry.get_password() {
            Ok(value) if !value.is_empty() => Ok(Some(value)),
            Ok(_) => Ok(None),
            Err(KeyringError::NoEntry) => Ok(None),
            Err(error) => Err(describe("read", &error)),
        }
    })
}

pub fn set(name: &str, value: &str) -> Result<(), String> {
    let _write = Write::begin(name);
    let name = name.to_owned();
    let value = Zeroizing::new(value.to_owned());
    bounded("write", timeout(), move || {
        entry(&name)?
            .set_password(&value)
            .map_err(|error| describe("write", &error))
    })
}

pub fn clear(name: &str) -> Result<(), String> {
    let _write = Write::begin(name);
    let name = name.to_owned();
    bounded("remove", timeout(), move || {
        match entry(&name)?.delete_credential() {
            Ok(()) | Err(KeyringError::NoEntry) => Ok(()),
            Err(error) => Err(describe("remove", &error)),
        }
    })
}

fn timeout() -> Duration {
    timeout_from(std::env::var(TIMEOUT_ENV).ok().as_deref())
}

fn timeout_from(value: Option<&str>) -> Duration {
    value
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .map_or(DEFAULT_TIMEOUT, |seconds| {
            Duration::from_secs(seconds).min(MAX_TIMEOUT)
        })
}

/// Run one credential-store call on its own thread and stop waiting after
/// `timeout`. On macOS a call can block on an access prompt; the OS call
/// cannot be cancelled, so it is left to finish in the background.
fn bounded<T: Send + 'static>(
    action: &'static str,
    timeout: Duration,
    call: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (sender, receiver) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("cortana-keychain".into())
        .spawn(move || {
            let _ = sender.send(call());
        })
        .map_err(|error| format!("start the secure storage call: {error}"))?;
    match receiver.recv_timeout(timeout) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "{action} secure storage entry: no answer within {}s (an OS access prompt may be waiting; set {TIMEOUT_ENV} to wait longer)",
            timeout.as_secs()
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(format!("{action} secure storage entry: the call stopped"))
        }
    }
}

/// Whether Desktop should keep its generated owner token in the OS keychain.
///
/// A macOS keychain item trusts the code signature that created it. An
/// ad-hoc signature (no Team ID) changes with every build, so after each
/// update, and for the separately built `cortana` runtime, macOS asks again
/// for access; a background `cortana serve` cannot answer that prompt. Such
/// builds keep the owner token in the owner-only (0600) secret file, as CLI
/// installs do. Other platforms are unaffected.
pub fn owner_token_uses_native_storage() -> bool {
    match std::env::var(OWNER_STORAGE_ENV).ok().as_deref() {
        Some("native") => return true,
        Some("file") => return false,
        _ => {}
    }
    #[cfg(target_os = "macos")]
    {
        let Ok(executable) = std::env::current_exe() else {
            return false;
        };
        std::process::Command::new("/usr/bin/codesign")
            .args(["--display", "--verbose=2"])
            .arg(executable)
            .output()
            .is_ok_and(|output| {
                output.status.success()
                    && signature_has_team_identity(&String::from_utf8_lossy(&output.stderr))
            })
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

/// Read `codesign --display --verbose=2` output: an ad-hoc or unsigned binary
/// has no Team ID.
#[cfg(any(target_os = "macos", test))]
fn signature_has_team_identity(details: &str) -> bool {
    let mut team = None;
    for line in details.lines() {
        let line = line.trim();
        if line == "Signature=adhoc" {
            return false;
        }
        if let Some(value) = line.strip_prefix("TeamIdentifier=") {
            team = Some(value.trim());
        }
    }
    team.is_some_and(|team| !team.is_empty() && team != "not set")
}

#[cfg(test)]
pub fn entry_name(name: &str) -> String {
    format!("{SERVICE_NAME}:{name}")
}

/// Whether this computer has a credential store at all. Reads no secret.
pub fn check_available() -> Result<(), String> {
    bounded("open", timeout(), || entry("availability").map(drop))
}

fn entry(name: &str) -> Result<Entry, String> {
    Entry::new(SERVICE_NAME, name).map_err(|error| describe("open", &error))
}

/// The message people see for a failed call. A computer without a credential
/// store needs an action from the person, not the library's own wording. The
/// store is only looked for once per process, hence the restart.
fn describe(action: &str, error: &KeyringError) -> String {
    match error {
        KeyringError::NoDefaultStore if cfg!(target_os = "linux") => "This computer has no \
            running keyring, so Cortana cannot use secure storage. Install or start one that \
            provides the Secret Service, such as GNOME Keyring or KWallet, then quit and reopen \
            Cortana."
            .into(),
        KeyringError::NoDefaultStore => {
            "The secure storage of this computer is unavailable. Quit and reopen Cortana.".into()
        }
        error => format!("{action} secure storage entry: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_reads_expire_and_writes_drop_them() {
        let name = "CORTANA_TEST_CACHED_SECRET";
        cache()
            .entries
            .insert(name.into(), (Instant::now(), Some("cached".into())));
        assert_eq!(get_cached(name), Ok(Some("cached".into())));
        forget_cached(name);
        assert!(!cache().entries.contains_key(name));
        // An expired entry is not served; a fresh read replaces it (or, with
        // no credential store in the test environment, fails uncached).
        cache().entries.insert(
            name.into(),
            (Instant::now() - CACHE_TTL, Some("expired".into())),
        );
        assert_ne!(get_cached(name), Ok(Some("expired".into())));
        forget_cached(name);
    }

    #[test]
    fn a_read_that_a_write_overlaps_is_not_kept() {
        let name = "CORTANA_TEST_OVERLAPPED_SECRET";
        let old = || Ok(Some("old".to_string()));
        // The store is read just before the write reaches it.
        let write = Write::begin(name);
        assert_eq!(cached_or(name, old), old());
        drop(write);
        let new = || Ok(Some("new".to_string()));
        assert_eq!(cached_or(name, new), new());
        // The whole write happens while a slow read is on its way back.
        forget_cached(name);
        let overlapped = cached_or(name, || {
            drop(Write::begin(name));
            old()
        });
        assert_eq!(overlapped, old());
        assert_eq!(cached_or(name, new), new());
        forget_cached(name);
    }

    #[test]
    fn a_missing_keyring_is_explained_in_plain_words() {
        let message = describe("open", &KeyringError::NoDefaultStore);
        assert!(!message.contains("default store"), "{message}");
        assert!(message.contains("reopen Cortana"), "{message}");
        #[cfg(target_os = "linux")]
        assert!(message.contains("keyring"), "{message}");
        assert!(describe("read", &KeyringError::NoEntry).starts_with("read secure storage"));
    }

    #[test]
    fn credential_store_calls_stop_waiting_after_the_timeout() {
        let (release, blocked) = mpsc::channel::<()>();
        let started = Instant::now();
        let error = bounded("read", Duration::from_millis(50), move || {
            let _ = blocked.recv();
            Ok(Some("late".to_string()))
        })
        .expect_err("an unanswered prompt must time out");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(error.contains("no answer within"), "{error}");
        assert!(error.contains(TIMEOUT_ENV), "{error}");
        drop(release);
        assert_eq!(
            bounded("read", Duration::from_secs(5), || Ok(7)),
            Ok(7),
            "an answered call returns its value"
        );
    }

    #[test]
    fn credential_store_timeout_is_configurable_and_bounded() {
        assert_eq!(timeout_from(None), DEFAULT_TIMEOUT);
        assert_eq!(timeout_from(Some("4")), Duration::from_secs(4));
        assert_eq!(timeout_from(Some("0")), DEFAULT_TIMEOUT);
        assert_eq!(timeout_from(Some("later")), DEFAULT_TIMEOUT);
        assert_eq!(timeout_from(Some("99999")), MAX_TIMEOUT);
    }

    #[test]
    fn only_team_signed_builds_count_as_a_stable_keychain_identity() {
        let developer_id = "Executable=/Applications/Cortana.app/Contents/MacOS/bun\nIdentifier=ai.cortana.desktop\nAuthority=Developer ID Application: Example (ABCDE12345)\nTeamIdentifier=ABCDE12345\n";
        assert!(signature_has_team_identity(developer_id));
        let ad_hoc = "Executable=/Applications/Cortana.app/Contents/MacOS/bun\nIdentifier=bun\nSignature=adhoc\nTeamIdentifier=not set\n";
        assert!(!signature_has_team_identity(ad_hoc));
        assert!(!signature_has_team_identity("TeamIdentifier=not set\n"));
        assert!(!signature_has_team_identity(""));
    }

    #[test]
    fn names_are_stable_and_do_not_include_secret_values() {
        assert_eq!(
            entry_name("CORTANA_QUERY_API_KEY"),
            "ai.cortana.desktop:CORTANA_QUERY_API_KEY"
        );
        assert!(!entry_name("CORTANA_QUERY_API_KEY").contains("private"));
    }
}
