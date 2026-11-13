use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use keyring::{Entry, Error as KeyringError};

const SERVICE_NAME: &str = "ai.cortana.desktop";
/// How long [`get_cached`] reuses a credential-store read.
const CACHE_TTL: Duration = Duration::from_secs(30);

type Cache = Mutex<HashMap<String, (Instant, Option<String>)>>;

/// Recent reads for [`get_cached`]. Writes through this module drop their
/// entry, so only a change made outside this process can be served stale,
/// and then for at most [`CACHE_TTL`].
fn cache() -> std::sync::MutexGuard<'static, HashMap<String, (Instant, Option<String>)>> {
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
    if let Some((read_at, value)) = cache().get(name)
        && read_at.elapsed() < CACHE_TTL
    {
        return Ok(value.clone());
    }
    let value = get(name)?;
    cache().insert(name.to_string(), (Instant::now(), value.clone()));
    Ok(value)
}

fn forget_cached(name: &str) {
    cache().remove(name);
}

/// The native credential-store adapter used only after an explicit Desktop
/// migration. Headless/runtime configurations continue to use their
/// environment or owner-only secret file paths.
pub fn get(name: &str) -> Result<Option<String>, String> {
    let entry = entry(name)?;
    match entry.get_password() {
        Ok(value) if !value.is_empty() => Ok(Some(value)),
        Ok(_) => Ok(None),
        Err(KeyringError::NoEntry) => Ok(None),
        Err(error) => Err(format!("read secure storage entry: {error}")),
    }
}

pub fn set(name: &str, value: &str) -> Result<(), String> {
    forget_cached(name);
    entry(name)?
        .set_password(value)
        .map_err(|error| format!("write secure storage entry: {error}"))
}

pub fn clear(name: &str) -> Result<(), String> {
    forget_cached(name);
    match entry(name)?.delete_credential() {
        Ok(()) | Err(KeyringError::NoEntry) => Ok(()),
        Err(error) => Err(format!("remove secure storage entry: {error}")),
    }
}

#[cfg(test)]
pub fn entry_name(name: &str) -> String {
    format!("{SERVICE_NAME}:{name}")
}

fn entry(name: &str) -> Result<Entry, String> {
    Entry::new(SERVICE_NAME, name).map_err(|error| format!("open secure storage entry: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_reads_expire_and_writes_drop_them() {
        let name = "CORTANA_TEST_CACHED_SECRET";
        cache().insert(name.into(), (Instant::now(), Some("cached".into())));
        assert_eq!(get_cached(name), Ok(Some("cached".into())));
        forget_cached(name);
        assert!(!cache().contains_key(name));
        // An expired entry is not served; a fresh read replaces it (or, with
        // no credential store in the test environment, fails uncached).
        cache().insert(
            name.into(),
            (Instant::now() - CACHE_TTL, Some("expired".into())),
        );
        assert_ne!(get_cached(name), Ok(Some("expired".into())));
        forget_cached(name);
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
