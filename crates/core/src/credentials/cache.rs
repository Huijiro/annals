//! The shared credential cache, keyed by Store ID, so that every process, git hooks included,
//! reuses keys instead of fetching them again (spec §8).
//!
//! An entry also records a fingerprint of the settings it was fetched for. Editing them makes it
//! unusable at once, and keys are never sent to an endpoint they were not fetched for, whatever
//! Store ID a bucket claims.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ulid::Ulid;

use super::host::CacheLocation;
use super::keychain;
use super::keys::Keys;
use crate::store::StoreId;

/// Keys are not used within this long of their `Expiration`.
const EXPIRY_MARGIN: SignedDuration = SignedDuration::from_mins(5);
/// How long keys are reused at most, and the whole lifetime of keys without an `Expiration`.
const MAX_AGE: SignedDuration = SignedDuration::from_hours(12);
const CLOCK_SKEW: SignedDuration = SignedDuration::from_mins(1);

/// Keys and when they were fetched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Held {
    pub keys: Keys,
    pub fetched_at: Timestamp,
}

impl Held {
    pub fn usable(&self, now: Timestamp) -> bool {
        let age = now.duration_since(self.fetched_at);
        age < MAX_AGE
            && age > -CLOCK_SKEW
            && self
                .keys
                .expiration
                .is_none_or(|end| end.duration_since(now) > EXPIRY_MARGIN)
    }
}

#[derive(Serialize, Deserialize)]
struct Cached {
    fingerprint: String,
    fetched_at: Timestamp,
    credentials: Value,
}

fn encode(fingerprint: &str, held: &Held) -> Result<Vec<u8>, String> {
    let cached = Cached {
        fingerprint: fingerprint.to_owned(),
        fetched_at: held.fetched_at,
        credentials: serde_json::from_str(&held.keys.to_process_json())
            .map_err(|error| error.to_string())?,
    };
    serde_json::to_vec(&cached).map_err(|error| error.to_string())
}

/// An entry that is damaged, expired or for other settings is no entry.
fn decode(fingerprint: &str, bytes: &[u8], now: Timestamp) -> Option<Held> {
    let cached: Cached = serde_json::from_slice(bytes).ok()?;
    if cached.fingerprint != fingerprint {
        return None;
    }
    let keys = Keys::from_process_json(cached.credentials.to_string().as_bytes(), now).ok()?;
    let held = Held {
        keys,
        fetched_at: cached.fetched_at,
    };
    held.usable(now).then_some(held)
}

fn service(store: StoreId) -> String {
    format!("mcp-docs-cache:{store}")
}

fn file(directory: &Path, store: StoreId) -> PathBuf {
    directory.join(format!("credentials-{store}.json"))
}

async fn read(location: &CacheLocation, store: StoreId) -> Result<Option<Vec<u8>>, String> {
    match location {
        CacheLocation::Off => Ok(None),
        CacheLocation::Keychain => keychain::get_own(service(store)).await,
        CacheLocation::Directory(directory) => {
            let path = file(directory, store);
            read_private(&path).map_err(|error| format!("cannot read {}: {error}", path.display()))
        }
    }
}

pub(super) async fn load(
    location: &CacheLocation,
    store: StoreId,
    fingerprint: &str,
    now: Timestamp,
) -> Result<Option<Held>, String> {
    Ok(read(location, store)
        .await?
        .and_then(|bytes| decode(fingerprint, &bytes, now)))
}

pub(super) async fn save(
    location: &CacheLocation,
    store: StoreId,
    fingerprint: &str,
    held: &Held,
) -> Result<(), String> {
    match location {
        CacheLocation::Off => Ok(()),
        CacheLocation::Keychain => {
            keychain::set_own(service(store), encode(fingerprint, held)?).await
        }
        CacheLocation::Directory(directory) => {
            write_private(&file(directory, store), &encode(fingerprint, held)?)
                .map_err(|error| format!("cannot write in {}: {error}", directory.display()))
        }
    }
}

/// Drops the entry if it still holds the rejected keys. Another process may already have
/// replaced them with good ones.
pub(super) async fn evict(
    location: &CacheLocation,
    store: StoreId,
    rejected: &Keys,
) -> Result<(), String> {
    let Some(bytes) = read(location, store).await? else {
        return Ok(());
    };
    let holds_other = serde_json::from_slice::<Cached>(&bytes).is_ok_and(|cached| {
        cached
            .credentials
            .get("AccessKeyId")
            .and_then(Value::as_str)
            != Some(rejected.access_key_id.as_str())
    });
    if holds_other {
        return Ok(());
    }
    match location {
        CacheLocation::Off => Ok(()),
        CacheLocation::Keychain => keychain::delete_own(service(store)).await,
        CacheLocation::Directory(directory) => {
            let path = file(directory, store);
            remove(&path).map_err(|error| format!("cannot remove {}: {error}", path.display()))
        }
    }
}

fn remove(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// A file that others can read is not trusted, and is removed.
fn read_private(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    #[cfg(unix)]
    let private = {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o077 == 0
    };
    #[cfg(not(unix))]
    let private = metadata.is_file();
    if !private {
        remove(path)?;
        return Ok(None);
    }
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Mode 0600 from the moment the file exists, and put in place by rename so that readers never
/// see half of it.
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let Some(directory) = path.parent() else {
        return Err(io::Error::other("the cache file has no directory"));
    };
    let mut directories = std::fs::DirBuilder::new();
    directories.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut directories, 0o700);
    directories.create(directory)?;
    let staging = directory.join(format!(".staging-{}", Ulid::generate()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options
        .open(&staging)
        .and_then(|mut file| file.write_all(bytes))
        .and_then(|()| std::fs::rename(&staging, path));
    if written.is_err() {
        remove(&staging)?;
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(time: &str) -> Timestamp {
        time.parse().unwrap()
    }

    fn held(key: &str, fetched: &str, expires: Option<&str>) -> Held {
        Held {
            keys: Keys {
                access_key_id: key.to_owned(),
                secret_access_key: "THISISAVERYLONGANDVERYOBVIOUSTESTSECRET".to_owned(),
                session_token: None,
                expiration: expires.map(at),
            },
            fetched_at: at(fetched),
        }
    }

    #[test]
    fn keys_are_used_until_five_minutes_before_expiry_or_for_twelve_hours() {
        let fetched = "2030-01-01T00:00:00Z";
        let forever = held("a", fetched, None);
        assert!(forever.usable(at(fetched)));
        assert!(forever.usable(at("2030-01-01T11:59:59Z")));
        assert!(!forever.usable(at("2030-01-01T12:00:00Z")));
        assert!(
            !forever.usable(at("2029-12-31T00:00:00Z")),
            "from the future"
        );

        let hour = held("a", fetched, Some("2030-01-01T01:00:00Z"));
        assert!(hour.usable(at("2030-01-01T00:54:59Z")));
        assert!(!hour.usable(at("2030-01-01T00:55:00Z")));

        let week = held("a", fetched, Some("2030-01-08T00:00:00Z"));
        assert!(
            !week.usable(at("2030-01-01T12:00:00Z")),
            "capped at 12 hours"
        );
    }

    #[tokio::test]
    async fn entries_are_private_and_bound_to_their_settings() {
        let runtime = tempfile::tempdir().unwrap();
        let location = CacheLocation::Directory(runtime.path().join("mcp-docs"));
        let store = StoreId(uuid::Uuid::new_v4());
        let now = at("2030-01-01T00:00:00Z");
        let first = held("THISISAVERYOBVIOUSTESTKEYONE", "2030-01-01T00:00:00Z", None);
        assert_eq!(load(&location, store, "f", now).await, Ok(None));
        save(&location, store, "f", &first).await.unwrap();
        assert_eq!(
            load(&location, store, "f", now).await,
            Ok(Some(first.clone()))
        );
        assert_eq!(
            load(&location, store, "other settings", now).await,
            Ok(None)
        );
        let other = StoreId(uuid::Uuid::new_v4());
        assert_eq!(load(&location, other, "f", now).await, Ok(None));

        let path = file(&runtime.path().join("mcp-docs"), store);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(load(&location, store, "f", now).await, Ok(None));
            assert!(!path.exists(), "a file others could read is removed");
            save(&location, store, "f", &first).await.unwrap();
        }

        // Evicting keys that were already replaced leaves the replacement.
        let second = held("THISISAVERYOBVIOUSTESTKEYTWO", "2030-01-01T00:00:00Z", None);
        save(&location, store, "f", &second).await.unwrap();
        evict(&location, store, &first.keys).await.unwrap();
        assert!(path.exists());
        evict(&location, store, &second.keys).await.unwrap();
        assert!(!path.exists());
        evict(&location, store, &second.keys).await.unwrap();
    }
}
