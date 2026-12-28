//! The Store Backend built on `object_store`, and the shared on-disk layout (spec §5).

use std::collections::{BTreeSet, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use bytes::Bytes;
use futures::TryStreamExt;
use object_store::local::LocalFileSystem;
use object_store::path::Path as Key;
use object_store::{ObjectStore, ObjectStoreExt, PutMode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use ulid::Ulid;
use uuid::Uuid;

use super::Store;
use super::types::{
    AppendAtomicity, AppendOutcome, CHECKPOINTS_KEPT, Capabilities, CurrentViewChange,
    CurrentViewSupport, DocId, ENTRY_FORMAT, Entry, LAYOUT_VERSION, ProbeRecord, ProjectId,
    RemovedContent, Result, RevId, Seq, StoreError, StoreId, SweepReport,
};

/// The file at a Store's root that holds its Store ID and layout version.
pub const MARKER: &str = "annals.json";
const PROBE_DIR: &str = "_probe";
pub(super) const CHECKPOINT_SUFFIX: &str = ".json.zst";
const CREATE_ATTEMPTS: u32 = 4;
const CREATE_BACKOFF: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(super) struct Marker {
    pub(super) store_id: StoreId,
    pub(super) layout_version: u32,
}

/// Read back after a failed create. Only the write id is parsed, so that losing to a writer with a
/// newer entry format still reports `SeqTaken`.
#[derive(Deserialize)]
pub(super) struct Committed {
    pub(super) write_id: Ulid,
}

/// Read before the rest of an entry, so that a newer format is recognised whatever its shape.
#[derive(Deserialize)]
struct Versioned {
    format: u32,
}

enum Created {
    New,
    /// The key already holds these bytes, which may be our own from an earlier attempt.
    Existing(Bytes),
}

#[derive(Debug)]
struct Objects {
    store: Arc<dyn ObjectStore>,
    provider: String,
    /// The root directory, for a local folder.
    folder: Option<PathBuf>,
}

impl Objects {
    async fn get(&self, key: &Key) -> Result<Option<Bytes>> {
        match self.store.get(key).await {
            Ok(found) => Ok(Some(found.bytes().await?)),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    async fn put(&self, key: &Key, bytes: Bytes) -> Result<()> {
        self.store.put(key, bytes.into()).await?;
        Ok(())
    }

    async fn delete(&self, key: &Key) -> Result<()> {
        match self.store.delete(key).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// A create-only write that settles ambiguous results by reading the key back.
    /// `AlreadyExists` does not prove the object exists (S3 answers 409 without writing), and
    /// `Generic` does not prove it is missing.
    async fn create(&self, key: &Key, bytes: Bytes) -> Result<Created> {
        let mut attempt = 1;
        loop {
            let error = match self
                .store
                .put_opts(key, bytes.clone().into(), PutMode::Create.into())
                .await
            {
                Ok(_) => return Ok(Created::New),
                Err(
                    error @ (object_store::Error::AlreadyExists { .. }
                    | object_store::Error::Generic { .. }),
                ) => error,
                Err(error) => return Err(error.into()),
            };
            if let Some(existing) = self.get(key).await? {
                return Ok(Created::Existing(existing));
            }
            if attempt == CREATE_ATTEMPTS {
                return Err(StoreError::Unavailable {
                    context: format!("a create-only write of {key} ({attempt} attempts)"),
                    source: error,
                });
            }
            tokio::time::sleep(CREATE_BACKOFF * attempt).await;
            attempt += 1;
        }
    }

    /// If a plain write works where a create-only one failed, the provider is at fault rather
    /// than the configuration or the network.
    async fn explain_create_failure(&self, failure: StoreError) -> StoreError {
        let key = probe_key();
        if self.put(&key, Bytes::from_static(b"probe")).await.is_err() {
            return failure;
        }
        if let Err(error) = self.delete(&key).await {
            return error;
        }
        let detail = match &self.folder {
            Some(root) => format!(
                "the filesystem holding {} cannot create hard links, which create-only writes need \
                 (exFAT and some network or FUSE mounts lack them). Move the Store to another \
                 filesystem. Cause: {failure}",
                root.display()
            ),
            None => format!("a plain write works but a create-only write does not: {failure}"),
        };
        self.unsupported(detail)
    }

    /// Writes a throwaway key twice with create-only writes: the second must be refused.
    async fn check_create_only(&self) -> Result<()> {
        let key = probe_key();
        if let Err(error) = self.create(&key, Bytes::from_static(b"first")).await {
            return Err(self.explain_create_failure(error).await);
        }
        let second = self
            .store
            .put_opts(
                &key,
                Bytes::from_static(b"second").into(),
                PutMode::Create.into(),
            )
            .await;
        let verdict = match second {
            Err(object_store::Error::AlreadyExists { .. }) => Ok(()),
            Ok(_) => Err(self.unsupported(
                "a second create-only write replaced the first, so the condition is ignored"
                    .to_owned(),
            )),
            Err(error) => Err(error.into()),
        };
        let cleanup = self.delete(&key).await;
        verdict?;
        cleanup
    }

    fn unsupported(&self, detail: String) -> StoreError {
        StoreError::ConditionalWritesUnsupported {
            provider: self.provider.clone(),
            detail,
        }
    }

    async fn read_marker(&self) -> Result<Option<Marker>> {
        self.get(&Key::from(MARKER))
            .await?
            .map(|bytes| parse_marker(&bytes))
            .transpose()
    }

    async fn open_marker(&self) -> Result<Marker> {
        if let Some(marker) = self.read_marker().await? {
            return Ok(marker);
        }
        // A provider that ignores create-only writes would accept the marker too, and leave
        // a Store behind that can never be used.
        self.check_create_only().await?;
        let key = Key::from(MARKER);
        let marker = Marker {
            store_id: StoreId(Uuid::new_v4()),
            layout_version: LAYOUT_VERSION,
        };
        match self.create(&key, encode(&key, &marker)?).await {
            Ok(Created::New) => Ok(marker),
            // Another creator won; its Store ID is the Store's.
            Ok(Created::Existing(bytes)) => parse_marker(&bytes),
            Err(error) => Err(self.explain_create_failure(error).await),
        }
    }
}

/// The Store ID of the folder Store at `root`, read from its marker without opening the
/// Store, or `None` when there is none.
pub fn folder_store_id(root: &std::path::Path) -> Result<Option<StoreId>> {
    match std::fs::read(root.join(MARKER)) {
        Ok(bytes) => Ok(Some(parse_marker(&bytes)?.store_id)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(StoreError::Backend(Box::new(error))),
    }
}

/// A Store kept in any `object_store` implementation with create-only writes, using the layout
/// shared by folders and buckets.
#[derive(Debug)]
pub struct ObjectBackend {
    objects: Objects,
    marker: Marker,
}

impl ObjectBackend {
    /// Opens the Store at the root of `store`, creating its marker if there is none. A Store that
    /// lives under a key prefix is passed in wrapped in `object_store::prefix::PrefixStore`.
    ///
    /// `provider` names the service in errors and probe records.
    pub async fn open(store: Arc<dyn ObjectStore>, provider: impl Into<String>) -> Result<Self> {
        Self::with_objects(Objects {
            store,
            provider: provider.into(),
            folder: None,
        })
        .await
    }

    /// Like [`open`](Self::open), but writes nothing: a Store with no marker is `None`.
    pub async fn open_existing(
        store: Arc<dyn ObjectStore>,
        provider: impl Into<String>,
    ) -> Result<Option<Self>> {
        let objects = Objects {
            store,
            provider: provider.into(),
            folder: None,
        };
        let marker = objects.read_marker().await?;
        Ok(marker.map(|marker| Self { objects, marker }))
    }

    /// Opens the folder Store at `root`, creating the directory if needed.
    pub async fn open_folder(root: PathBuf) -> Result<Self> {
        let root = blocking(move || create_root(&root)).await?;
        let store = LocalFileSystem::new_with_prefix(&root)?.with_fsync(true);
        Self::with_objects(Objects {
            store: Arc::new(store),
            provider: "local folder".to_owned(),
            folder: Some(root),
        })
        .await
    }

    async fn with_objects(objects: Objects) -> Result<Self> {
        let marker = objects.open_marker().await?;
        Ok(Self { objects, marker })
    }

    async fn delete_matching(
        &self,
        prefix: &Key,
        matches: impl Fn(&Key) -> bool + Send,
    ) -> Result<usize> {
        let listed: Vec<_> = self.objects.store.list(Some(prefix)).try_collect().await?;
        let mut deleted = 0;
        for meta in listed.iter().filter(|meta| matches(&meta.location)) {
            self.objects.delete(&meta.location).await?;
            deleted += 1;
        }
        Ok(deleted)
    }

    fn writable(&self) -> Result<()> {
        if self.read_only() {
            return Err(StoreError::NewerLayout {
                found: self.marker.layout_version,
                supported: LAYOUT_VERSION,
            });
        }
        Ok(())
    }
}

#[async_trait]
impl Store for ObjectBackend {
    fn id(&self) -> StoreId {
        self.marker.store_id
    }

    fn layout_version(&self) -> u32 {
        self.marker.layout_version
    }

    fn read_only(&self) -> bool {
        self.marker.layout_version > LAYOUT_VERSION
    }

    async fn probe(&self) -> Result<Capabilities> {
        self.writable()?;
        self.objects.check_create_only().await?;
        Ok(Capabilities {
            append_atomicity: AppendAtomicity::TwoStep,
            current_view: CurrentViewSupport::ClientWrites,
            fast_sync: false,
            verified: Some(ProbeRecord {
                at: SystemTime::now(),
                provider: self.objects.provider.clone(),
            }),
        })
    }

    async fn append(
        &self,
        project: &ProjectId,
        entry: &Entry,
        revisions: &[(DocId, RevId, Bytes)],
    ) -> Result<AppendOutcome> {
        self.writable()?;
        let key = log_key(project, entry.seq)?;
        if entry.seq < Seq::FIRST {
            return Err(StoreError::InvalidKey {
                key: key.to_string(),
                reason: format!("the Change Log starts at {}", Seq::FIRST),
            });
        }
        for (doc, rev, body) in revisions {
            self.objects
                .put(&revision_key(project, *doc, *rev)?, body.clone())
                .await?;
        }
        match self.objects.create(&key, encode(&key, entry)?).await? {
            Created::New => Ok(AppendOutcome::Appended),
            Created::Existing(bytes) => {
                let committed: Committed = decode(&key, &bytes)?;
                Ok(if committed.write_id == entry.write_id {
                    AppendOutcome::Appended
                } else {
                    AppendOutcome::SeqTaken
                })
            }
        }
    }

    async fn entry(&self, project: &ProjectId, seq: Seq) -> Result<Option<Entry>> {
        let key = log_key(project, seq)?;
        let Some(bytes) = self.objects.get(&key).await? else {
            return Ok(None);
        };
        let entry = decode_entry(&key, seq, &bytes)?;
        if entry.seq != seq {
            return Err(StoreError::Corrupt {
                key: key.to_string(),
                reason: format!("it says it is entry {}", entry.seq),
            });
        }
        Ok(Some(entry))
    }

    async fn revision(&self, project: &ProjectId, doc: DocId, rev: RevId) -> Result<Option<Bytes>> {
        self.objects.get(&revision_key(project, doc, rev)?).await
    }

    async fn checkpoints(&self, project: &ProjectId) -> Result<Vec<Seq>> {
        let prefix = project_key(project, "checkpoints")?;
        let listed: Vec<_> = self.objects.store.list(Some(&prefix)).try_collect().await?;
        let mut seqs: Vec<Seq> = listed
            .iter()
            .filter_map(|meta| {
                let name = relative(&prefix, &meta.location)?;
                Seq::from_key(name.strip_suffix(CHECKPOINT_SUFFIX)?)
            })
            .collect();
        seqs.sort_unstable();
        Ok(seqs)
    }

    async fn checkpoint(&self, project: &ProjectId, seq: Seq) -> Result<Option<Bytes>> {
        self.objects.get(&checkpoint_key(project, seq)?).await
    }

    async fn put_checkpoint(&self, project: &ProjectId, seq: Seq, bytes: Bytes) -> Result<()> {
        self.writable()?;
        self.objects
            .create(&checkpoint_key(project, seq)?, bytes)
            .await?;
        Ok(())
    }

    async fn write_current_view(
        &self,
        project: &ProjectId,
        changes: &[CurrentViewChange],
    ) -> Result<()> {
        self.writable()?;
        let keyed = changes
            .iter()
            .map(|change| Ok((current_key(project, change.path())?, change)))
            .collect::<Result<Vec<_>>>()?;
        for (key, change) in keyed {
            match change {
                CurrentViewChange::Put { bytes, .. } => {
                    self.objects.put(&key, bytes.clone()).await?;
                }
                CurrentViewChange::Delete { .. } => self.objects.delete(&key).await?,
            }
        }
        Ok(())
    }

    async fn erase_revision(&self, project: &ProjectId, doc: DocId, rev: RevId) -> Result<()> {
        self.writable()?;
        let key = revision_key(project, doc, rev)?;
        self.objects.delete(&key).await?;
        if let Some(root) = &self.objects.folder {
            let file = root.join(key.as_ref());
            blocking(move || remove_staged_copies(&file)).await?;
        }
        Ok(())
    }

    async fn remove_content(&self, project: &ProjectId) -> Result<RemovedContent> {
        self.writable()?;
        let mut removed = RemovedContent::default();
        // Only keys of exactly our shape go: a Project whose id nests under this one keeps
        // its objects under the same prefixes.
        let prefix = project_key(project, "revisions")?;
        removed.revisions = self
            .delete_matching(&prefix, |key| parse_revision_key(&prefix, key).is_some())
            .await?;
        let prefix = project_key(project, "checkpoints")?;
        removed.checkpoints = self
            .delete_matching(&prefix, |key| {
                relative(&prefix, key)
                    .and_then(|name| name.strip_suffix(CHECKPOINT_SUFFIX))
                    .and_then(Seq::from_key)
                    .is_some()
            })
            .await?;
        let prefix = project_key(project, "current")?;
        removed.views = self
            .delete_matching(&prefix, |key| {
                relative(&prefix, key).is_some_and(is_view_path)
            })
            .await?;
        if let Some(root) = self.objects.folder.clone() {
            let folder = project_folder(&root, project);
            let dirs = ["revisions", "checkpoints", "current"]
                .map(|name| (folder.join(name), true))
                .to_vec();
            blocking(move || remove_staging_files(&root, dirs, Duration::ZERO, false).map(drop))
                .await?;
        }
        Ok(removed)
    }

    async fn projects(&self) -> Result<Vec<ProjectId>> {
        let prefix = Key::from("projects");
        let mut listed = self.objects.store.list(Some(&prefix));
        let mut found = BTreeSet::new();
        while let Some(meta) = listed.try_next().await? {
            if let Some(id) = relative(&prefix, &meta.location).and_then(owning_project) {
                found.insert(id);
            }
        }
        Ok(found.into_iter().collect())
    }

    async fn sweep(
        &self,
        project: &ProjectId,
        keep: &HashSet<(DocId, RevId)>,
        grace: Duration,
        dry_run: bool,
    ) -> Result<SweepReport> {
        self.writable()?;
        let mut report = SweepReport::default();
        let prefix = project_key(project, "revisions")?;
        let listed: Vec<_> = self.objects.store.list(Some(&prefix)).try_collect().await?;
        for meta in listed {
            // Anything that is not exactly a Revision key is left alone, including the objects of
            // a Project whose id nests under this one.
            let Some(id) = parse_revision_key(&prefix, &meta.location) else {
                continue;
            };
            // The age is the Store's own record: the time in a Revision id is when its writer
            // made it up, not when the object arrived.
            if keep.contains(&id) || !older_than(SystemTime::from(meta.last_modified), grace) {
                continue;
            }
            if !dry_run {
                self.objects.delete(&meta.location).await?;
            }
            report.revisions.push(id);
        }
        report.revisions.sort_unstable();
        let checkpoints = self.checkpoints(project).await?;
        let surplus = checkpoints.len().saturating_sub(CHECKPOINTS_KEPT);
        for &seq in &checkpoints[..surplus] {
            if !dry_run {
                self.objects.delete(&checkpoint_key(project, seq)?).await?;
            }
            report.checkpoints.push(seq);
        }
        if let Some(root) = self.objects.folder.clone() {
            // The root may hold files that are not ours, so only the marker's leftovers go
            // from there.
            let dirs = vec![
                (root.clone(), false),
                (root.join(PROBE_DIR), false),
                (project_folder(&root, project), true),
            ];
            report.staging_files =
                blocking(move || remove_staging_files(&root, dirs, grace, dry_run)).await?;
        }
        Ok(report)
    }
}

/// The Project that a key under `projects/` belongs to, if it is a log entry or a Revision.
/// Either one shows a Project: a first write that never committed leaves only a Revision.
pub(super) fn owning_project(key: &str) -> Option<ProjectId> {
    let (rest, file) = key.rsplit_once('/')?;
    let id = if let Some(stem) = file.strip_suffix(".json") {
        Seq::from_key(stem)?;
        rest.strip_suffix("/log")?
    } else {
        parse_ulid(file.strip_suffix(".md")?)?;
        let (rest, doc) = rest.rsplit_once('/')?;
        parse_ulid(doc)?;
        rest.strip_suffix("/revisions")?
    };
    ProjectId::new(id).ok()
}

pub(super) fn project_key(project: &ProjectId, rest: &str) -> Result<Key> {
    let key = format!("projects/{project}/{rest}");
    Key::parse(&key).map_err(|error| StoreError::InvalidKey {
        reason: error.to_string(),
        key,
    })
}

pub(super) fn log_key(project: &ProjectId, seq: Seq) -> Result<Key> {
    project_key(project, &format!("log/{}.json", seq.key()))
}

pub(super) fn revision_key(project: &ProjectId, doc: DocId, rev: RevId) -> Result<Key> {
    project_key(project, &format!("revisions/{doc}/{rev}.md"))
}

pub(super) fn checkpoint_key(project: &ProjectId, seq: Seq) -> Result<Key> {
    project_key(
        project,
        &format!("checkpoints/{}{CHECKPOINT_SUFFIX}", seq.key()),
    )
}

/// Current View paths come from Slugs, so they are checked rather than silently re-encoded.
pub(super) fn current_key(project: &ProjectId, path: &str) -> Result<Key> {
    let valid = path.split('/').all(|segment| {
        !matches!(segment, "" | "." | "..")
            && !segment.contains(|c: char| c.is_control() || c == '\\')
            // `name#<digits>` is how a local folder names its staging files.
            && staging_stem(segment).is_none()
    });
    if !valid {
        return Err(StoreError::InvalidKey {
            key: path.to_owned(),
            reason: "a Current View path is relative, has no empty, '.' or '..' segments, no \
                     backslashes or control characters, and no segment ending in '#<digits>'"
                .to_owned(),
        });
    }
    project_key(project, &format!("current/{path}"))
}

fn probe_key() -> Key {
    Key::from(format!("{PROBE_DIR}/{}", Ulid::generate()))
}

pub(super) fn relative<'a>(prefix: &Key, key: &'a Key) -> Option<&'a str> {
    key.as_ref()
        .strip_prefix(prefix.as_ref())?
        .strip_prefix('/')
}

pub(super) fn parse_revision_key(prefix: &Key, key: &Key) -> Option<(DocId, RevId)> {
    let (doc, file) = relative(prefix, key)?.split_once('/')?;
    let rev = file.strip_suffix(".md")?;
    Some((DocId(parse_ulid(doc)?), RevId(parse_ulid(rev)?)))
}

/// Whether a path under `current/` is one the Current View writes: `doc/<slug>.md`,
/// `adr/<slug>.md` or `journal/<slug>/<stamp>-<revision>.md`.
pub(super) fn is_view_path(path: &str) -> bool {
    let segments: Vec<&str> = path.split('/').collect();
    match segments.as_slice() {
        ["doc" | "adr", file] => file.ends_with(".md"),
        ["journal", _, file] => file
            .strip_suffix(".md")
            .and_then(|stem| stem.rsplit_once('-'))
            .is_some_and(|(_, rev)| parse_ulid(rev).is_some()),
        _ => false,
    }
}

/// Accepts only the canonical spelling, which is the one we write.
fn parse_ulid(text: &str) -> Option<Ulid> {
    Ulid::from_string(text)
        .ok()
        .filter(|id| id.to_string() == text)
}

pub(super) fn encode(key: &Key, value: &impl Serialize) -> Result<Bytes> {
    serde_json::to_vec(value)
        .map(Bytes::from)
        .map_err(|error| StoreError::Backend(format!("cannot encode {key}: {error}").into()))
}

pub(super) fn decode<T: DeserializeOwned>(key: &Key, bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|error| StoreError::Corrupt {
        key: key.to_string(),
        reason: error.to_string(),
    })
}

/// Valid JSON with a format number that still does not decode is something a newer annals
/// wrote: an operation, field or value this one does not know (ADR 0009).
pub(super) fn decode_entry(key: &Key, seq: Seq, bytes: &[u8]) -> Result<Entry> {
    let Versioned { format } = decode(key, bytes)?;
    if format > ENTRY_FORMAT {
        return Err(StoreError::UnknownEntry {
            seq,
            reason: format!("it has format {format}, newer than {ENTRY_FORMAT}"),
        });
    }
    serde_json::from_slice(bytes).map_err(|error| StoreError::UnknownEntry {
        seq,
        reason: error.to_string(),
    })
}

pub(super) fn parse_marker(bytes: &[u8]) -> Result<Marker> {
    let key = Key::from(MARKER);
    let marker: Marker = decode(&key, bytes)?;
    if marker.layout_version == 0 {
        return Err(StoreError::Corrupt {
            key: key.to_string(),
            reason: "layout version 0 does not exist".to_owned(),
        });
    }
    Ok(marker)
}

async fn blocking<T: Send + 'static>(
    task: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(task)
        .await
        .map_err(|error| StoreError::Backend(Box::new(error)))?
        .map_err(|error| StoreError::Backend(Box::new(error)))
}

/// `LocalFileSystem` only fsyncs directories below its root, so the root's own creation is made
/// durable here.
fn create_root(root: &std::path::Path) -> io::Result<PathBuf> {
    let root = std::path::absolute(root)?;
    let existing = root.ancestors().find(|dir| dir.exists());
    std::fs::create_dir_all(&root)?;
    // Directories cannot be portably opened and synced elsewhere.
    #[cfg(unix)]
    if existing != Some(root.as_path()) {
        for dir in root.ancestors().skip(1) {
            std::fs::File::open(dir)?.sync_all()?;
            if existing == Some(dir) {
                break;
            }
        }
    }
    std::fs::canonicalize(&root)
}

fn project_folder(root: &std::path::Path, project: &ProjectId) -> PathBuf {
    root.join("projects").join(project.as_str())
}

fn older_than(modified: SystemTime, grace: Duration) -> bool {
    // A modification time in the future (clock skew) counts as new.
    SystemTime::now()
        .duration_since(modified)
        .is_ok_and(|age| age > grace)
}

/// The destination name of a `LocalFileSystem` staging file, `<name>#<digits>`.
fn staging_stem(name: &str) -> Option<&str> {
    let (stem, digits) = name.rsplit_once('#')?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then_some(stem)
}

/// Removes the staging files a writer of `file` may have left behind, whatever their age.
fn remove_staged_copies(file: &std::path::Path) -> io::Result<()> {
    let (Some(dir), Some(name)) = (file.parent(), file.file_name()) else {
        return Ok(());
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let found = entry.file_name();
        if found.to_str().and_then(staging_stem) != name.to_str() {
            continue;
        }
        match std::fs::remove_file(entry.path()) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

/// `list` hides staging files, so a crash's leftovers are only found by walking the filesystem.
fn remove_staging_files(
    root: &std::path::Path,
    mut pending: Vec<(PathBuf, bool)>,
    grace: Duration,
    dry_run: bool,
) -> io::Result<Vec<String>> {
    let mut removed = Vec::new();
    while let Some((dir, recurse)) = pending.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                if recurse {
                    pending.push((entry.path(), true));
                }
                continue;
            }
            let name = entry.file_name();
            let Some(stem) = name.to_str().and_then(staging_stem) else {
                continue;
            };
            if dir == root && stem != MARKER {
                continue;
            }
            // A live writer may remove its staging file while we look at it.
            let outcome = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .and_then(|modified| {
                    if !older_than(modified, grace) {
                        return Ok(false);
                    }
                    if !dry_run {
                        std::fs::remove_file(entry.path())?;
                    }
                    Ok(true)
                });
            match outcome {
                Ok(true) => {
                    let path = entry.path();
                    let inside = path.strip_prefix(root).unwrap_or(&path);
                    removed.push(inside.display().to_string());
                }
                Ok(false) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(removed)
}
