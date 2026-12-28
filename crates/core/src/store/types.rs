//! The typed values that cross the [`Store`](super::Store) boundary (ADR 0007).

use std::fmt;
use std::str::FromStr;
use std::time::SystemTime;

use bytes::Bytes;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ulid::Ulid;
use uuid::Uuid;

use crate::change::{Change, RevisionEnvelope};
use crate::credentials::CredentialError;

/// The newest Store layout this binary can write.
pub const LAYOUT_VERSION: u32 = 1;

/// The Change Log entry format this binary writes.
pub const ENTRY_FORMAT: u32 = 1;

/// How many of a Project's Checkpoints a sweep leaves.
pub const CHECKPOINTS_KEPT: usize = 3;

pub type Result<T> = std::result::Result<T, StoreError>;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(
        "the Store could not complete {context}: {source}. Check that its folder or endpoint is \
         reachable and writable, then retry"
    )]
    Unavailable {
        context: String,
        #[source]
        source: object_store::Error,
    },
    #[error("not found in the Store: {0}. Check that the Store's folder or bucket still exists")]
    NotFound(String),
    #[error("{provider} cannot be used as a Store, because create-only writes fail: {detail}")]
    ConditionalWritesUnsupported { provider: String, detail: String },
    #[error(
        "the Store has layout version {found}, but this annals only knows up to {supported}, so \
         the Store is read-only. Upgrade annals to write to it"
    )]
    NewerLayout { found: u32, supported: u32 },
    #[error("invalid Store key {key:?}: {reason}")]
    InvalidKey { key: String, reason: String },
    #[error("corrupt object {key:?} in the Store: {reason}")]
    Corrupt { key: String, reason: String },
    #[error(
        "Change Log entry {seq} cannot be understood by this annals ({reason}), so syncing stops \
         there. Upgrade annals"
    )]
    UnknownEntry { seq: Seq, reason: String },
    #[error("invalid Store URL {url:?}: {reason}")]
    InvalidUrl { url: String, reason: String },
    #[error("unsupported Store: {0}")]
    Unsupported(String),
    #[error("the Store's settings are incomplete: {0}")]
    Settings(String),
    #[error(transparent)]
    Credentials(#[from] CredentialError),
    #[error(
        "the Store refused access: {0}. Check that the credentials are current and may read and \
         write this bucket and prefix, with `annals store check`"
    )]
    AccessDenied(#[source] Box<object_store::Error>),
    #[error(
        "the git repository of the Store could not be used: {0}. Check that it is reachable and \
         that your git credentials may push to it, with `annals store check`"
    )]
    Git(#[from] annals_git::GitError),
    #[error("Store backend error: {0}")]
    Backend(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl From<object_store::Error> for StoreError {
    fn from(error: object_store::Error) -> Self {
        match error {
            object_store::Error::NotFound { .. } => Self::NotFound(error.to_string()),
            object_store::Error::InvalidPath { ref source } => Self::InvalidKey {
                reason: source.to_string(),
                key: String::new(),
            },
            object_store::Error::PermissionDenied { .. }
            | object_store::Error::Unauthenticated { .. } => Self::AccessDenied(Box::new(error)),
            // A credential source fails inside a request; its own words are what help.
            object_store::Error::Generic { store, source } => {
                match source.downcast::<CredentialError>() {
                    Ok(credentials) => Self::Credentials(*credentials),
                    Err(source) => Self::Unavailable {
                        context: "a request".to_owned(),
                        source: object_store::Error::Generic { store, source },
                    },
                }
            }
            _ => Self::Backend(Box::new(error)),
        }
    }
}

/// A Store's identity, fixed when its marker is created.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StoreId(pub Uuid);

impl fmt::Display for StoreId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A Project id: `/`-separated segments of `[a-z0-9][a-z0-9._-]*`, so that both a slug and a
/// normalised git remote are valid.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(try_from = "String", into = "String")]
pub struct ProjectId(String);

impl ProjectId {
    pub fn new(id: impl Into<String>) -> Result<Self> {
        let id = id.into();
        let is_start = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
        let valid = id.split('/').all(|segment| {
            segment.starts_with(is_start)
                && segment
                    .chars()
                    .all(|c| is_start(c) || matches!(c, '.' | '_' | '-'))
        });
        if valid {
            Ok(Self(id))
        } else {
            Err(StoreError::InvalidKey {
                key: id,
                reason: "a Project id is one or more '/'-separated segments of lowercase letters, \
                         digits, '.', '_' and '-', each starting with a letter or digit"
                    .to_owned(),
            })
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ProjectId {
    type Error = StoreError;

    fn try_from(id: String) -> Result<Self> {
        Self::new(id)
    }
}

impl From<ProjectId> for String {
    fn from(id: ProjectId) -> Self {
        id.0
    }
}

impl FromStr for ProjectId {
    type Err = StoreError;

    fn from_str(id: &str) -> Result<Self> {
        Self::new(id)
    }
}

impl fmt::Display for ProjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A Change Log sequence number. Entries are numbered densely from [`Seq::FIRST`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct Seq(pub u64);

impl Seq {
    pub const FIRST: Self = Self(1);

    // Wide enough for u64::MAX, so keys sort in numeric order.
    const KEY_WIDTH: usize = 20;

    pub fn next(self) -> Option<Self> {
        self.0.checked_add(1).map(Self)
    }

    pub fn key(self) -> String {
        format!("{:0width$}", self.0, width = Self::KEY_WIDTH)
    }

    pub fn from_key(key: &str) -> Option<Self> {
        if key.len() != Self::KEY_WIDTH || !key.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        key.parse().ok().map(Self)
    }
}

impl fmt::Display for Seq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

macro_rules! ulid_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
            JsonSchema,
        )]
        #[serde(transparent)]
        pub struct $name(#[schemars(with = "String")] pub Ulid);

        impl $name {
            pub fn generate() -> Self {
                Self(Ulid::generate())
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

ulid_id!(
    /// A Document's id.
    DocId
);
ulid_id!(
    /// A Revision's id.
    RevId
);

/// One Change Log entry. Creating it is the commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub format: u32,
    pub seq: Seq,
    /// Lets a writer recognise its own commit after an ambiguous error. It lives in the body
    /// because a local folder cannot hold object metadata.
    pub write_id: Ulid,
    pub change: Change,
    pub envelope: RevisionEnvelope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendAtomicity {
    /// Revisions and the entry become visible in one step.
    SingleStep,
    /// Revisions are written first; the entry then commits them.
    TwoStep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CurrentViewSupport {
    ClientWrites,
    BackendManaged,
    None,
}

/// When a Store passed its check, and against which provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeRecord {
    pub at: SystemTime,
    pub provider: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capabilities {
    pub append_atomicity: AppendAtomicity,
    pub current_view: CurrentViewSupport,
    /// Whether `entries_since` is better than fetching one entry at a time.
    pub fast_sync: bool,
    pub verified: Option<ProbeRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendOutcome {
    Appended,
    /// Another writer committed this sequence number. Replay it, re-check the change, and retry
    /// at the next number or reject.
    SeqTaken,
}

/// One change to the Current View. Paths are relative to the Project's `current/` directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CurrentViewChange {
    Put { path: String, bytes: Bytes },
    Delete { path: String },
}

impl CurrentViewChange {
    pub fn path(&self) -> &str {
        match self {
            Self::Put { path, .. } | Self::Delete { path } => path,
        }
    }
}

/// How many objects of a Project that moved away were deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub struct RemovedContent {
    pub revisions: usize,
    pub checkpoints: usize,
    pub views: usize,
}

/// What a sweep deleted, or in a dry run would delete.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepReport {
    /// Revisions that were not to be kept.
    pub revisions: Vec<(DocId, RevId)>,
    /// Leftover staging files, relative to the folder (local folders only).
    pub staging_files: Vec<String>,
    /// Checkpoints older than the latest [`CHECKPOINTS_KEPT`].
    pub checkpoints: Vec<Seq>,
}
