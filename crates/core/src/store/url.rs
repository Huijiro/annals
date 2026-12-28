//! Opening a Store from its URL.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use object_store::memory::InMemory;

use super::types::{Result, StoreError};
use super::{GitLocation, ObjectBackend, Store};

const RESERVED_SCHEMES: [&str; 1] = ["annals+https"];

/// Opens the Store at `url`, creating it if it does not exist yet: `file:///absolute`,
/// `file://relative` (resolved against `base_dir`) or `memory://`. An `s3://` Store also needs
/// settings and credentials, so it is opened with [`open_s3`](super::open_s3), and a git Store a
/// place for its copy, so it is opened with [`GitBackend::open`](super::GitBackend::open).
///
/// The path of a `file://` URL is taken literally, with no percent-decoding.
pub async fn open_store(url: &str, base_dir: Option<&Path>) -> Result<Arc<dyn Store>> {
    let invalid = |reason: &str| StoreError::InvalidUrl {
        url: url.to_owned(),
        reason: reason.to_owned(),
    };
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| invalid("expected a URL such as file:///path/to/store"))?;
    let backend = match scheme {
        "file" => ObjectBackend::open_folder(folder_root(url, rest, base_dir)?).await?,
        "memory" => {
            if !rest.is_empty() {
                return Err(invalid("a memory Store takes no path; use memory://"));
            }
            ObjectBackend::open(Arc::new(InMemory::new()), "memory").await?
        }
        "s3" => {
            return Err(StoreError::Unsupported(
                "an s3:// Store needs the endpoint and credentials of its User Config entry; \
                 add one with `annals store add`"
                    .to_owned(),
            ));
        }
        _ if GitLocation::is_git(url) => {
            return Err(StoreError::Unsupported(
                "a git Store needs somewhere to keep its local copy; open it through the User \
                 Config"
                    .to_owned(),
            ));
        }
        reserved if RESERVED_SCHEMES.contains(&reserved) => {
            return Err(StoreError::Unsupported(format!(
                "{reserved}:// is reserved for a later version; use a file:// Store"
            )));
        }
        _ => {
            return Err(invalid(
                "unknown scheme; use file://, s3://, git+ssh:// or git+https://",
            ));
        }
    };
    Ok(Arc::new(backend))
}

/// The folder a `file://` URL names, or `None` for a URL of another scheme.
pub fn folder_of(url: &str, base_dir: Option<&Path>) -> Result<Option<PathBuf>> {
    url.strip_prefix("file://")
        .map(|rest| folder_root(url, rest, base_dir))
        .transpose()
}

fn folder_root(url: &str, rest: &str, base_dir: Option<&Path>) -> Result<PathBuf> {
    let invalid = |reason: &str| StoreError::InvalidUrl {
        url: url.to_owned(),
        reason: reason.to_owned(),
    };
    if rest.is_empty() {
        return Err(invalid("the folder path is missing"));
    }
    let path = folder_path(rest);
    if path.has_root() {
        Ok(path)
    } else {
        Ok(base_dir
            .ok_or_else(|| {
                invalid("a relative folder needs a base directory; use file:///absolute")
            })?
            .join(path))
    }
}

fn folder_path(rest: &str) -> PathBuf {
    // In `file:///C:/dir` the slash before the drive letter is URL syntax, not part of the path.
    if cfg!(windows)
        && let Some(drive) = rest.strip_prefix('/')
        && drive.chars().nth(1) == Some(':')
    {
        return PathBuf::from(drive);
    }
    PathBuf::from(rest)
}
