//! The Store: where a Project's memory lives. It speaks in Change Log terms, not objects
//! (ADR 0007).

mod object;
mod presets;
mod reauth;
mod s3;
mod types;
mod url;

use std::collections::HashSet;
use std::fmt::Debug;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;

pub use object::{MARKER, ObjectBackend, folder_store_id};
pub use presets::{Preset, PresetInput};
pub use s3::{Addressing, S3Location, S3Settings, open_s3, s3_objects};
pub use types::{
    AppendAtomicity, AppendOutcome, CHECKPOINTS_KEPT, Capabilities, CurrentViewChange,
    CurrentViewSupport, DocId, ENTRY_FORMAT, Entry, LAYOUT_VERSION, ProbeRecord, ProjectId,
    RemovedContent, Result, RevId, Seq, StoreError, StoreId, SweepReport,
};
pub use url::{folder_of, open_store};

/// A Store Backend. The commit rule (ADR 0006) is the caller's job: this trait only guarantees
/// that at most one writer gets each sequence number.
///
/// Every method that writes returns [`StoreError::NewerLayout`] on a read-only Store.
#[async_trait]
pub trait Store: Debug + Send + Sync {
    fn id(&self) -> StoreId;

    fn layout_version(&self) -> u32;

    /// True when the Store's layout is newer than this binary knows (ADR 0009).
    fn read_only(&self) -> bool;

    /// Checks that the Store supports create-only writes, and reports what it can do.
    async fn probe(&self) -> Result<Capabilities>;

    /// Commits `entry` at `entry.seq`, along with the Revisions it names.
    ///
    /// After an error the outcome may be unknown. Calling again with the same entry is safe, and
    /// reports [`AppendOutcome::Appended`] if the first call did commit.
    async fn append(
        &self,
        project: &ProjectId,
        entry: &Entry,
        revisions: &[(DocId, RevId, Bytes)],
    ) -> Result<AppendOutcome>;

    /// An entry written by a newer mcp-docs is [`StoreError::UnknownEntry`], never skipped.
    async fn entry(&self, project: &ProjectId, seq: Seq) -> Result<Option<Entry>>;

    /// Up to `limit` entries following `after`, or from the start of the log.
    async fn entries_since(
        &self,
        project: &ProjectId,
        after: Option<Seq>,
        limit: usize,
    ) -> Result<Vec<Entry>> {
        let mut entries = Vec::new();
        let mut next = match after {
            None => Some(Seq::FIRST),
            Some(seq) => seq.next(),
        };
        // Fetch by number, never by listing: listing order is not guaranteed.
        while let Some(seq) = next {
            if entries.len() >= limit {
                break;
            }
            let Some(entry) = self.entry(project, seq).await? else {
                break;
            };
            entries.push(entry);
            next = seq.next();
        }
        Ok(entries)
    }

    async fn revision(&self, project: &ProjectId, doc: DocId, rev: RevId) -> Result<Option<Bytes>>;

    /// The sequence numbers that have a Checkpoint, in ascending order.
    async fn checkpoints(&self, project: &ProjectId) -> Result<Vec<Seq>>;

    async fn checkpoint(&self, project: &ProjectId, seq: Seq) -> Result<Option<Bytes>>;

    /// Writes a Checkpoint unless one already exists at `seq`. Its content is determined by the
    /// log, so an existing one counts as success.
    async fn put_checkpoint(&self, project: &ProjectId, seq: Seq, bytes: Bytes) -> Result<()>;

    /// Applies the changes in order. All paths are validated before any change is made.
    async fn write_current_view(
        &self,
        project: &ProjectId,
        changes: &[CurrentViewChange],
    ) -> Result<()>;

    /// Destroys the content of one Revision, and any staged copy of it. Succeeds when it is
    /// already gone. The caller must have committed the `erased` entry first (ADR 0008).
    async fn erase_revision(&self, project: &ProjectId, doc: DocId, rev: RevId) -> Result<()>;

    /// Deletes everything a Project has except its Change Log: Revisions, Checkpoints, the
    /// Current View and staging files. Only for a Project whose log ends in `moved`, which is
    /// what keeps those who still come here told where it went.
    async fn remove_content(&self, project: &ProjectId) -> Result<RemovedContent>;

    /// The Projects that have anything in the Store, in order.
    async fn projects(&self) -> Result<Vec<ProjectId>>;

    /// Deletes Revisions that are not in `keep` and are older than `grace`, leftover staging
    /// files of that age, and all but the latest [`CHECKPOINTS_KEPT`] Checkpoints. With
    /// `dry_run`, only reports them.
    ///
    /// `keep` must hold every Revision named anywhere in the Project's Change Log and not
    /// erased by it. The grace period protects Revisions whose entry is still being written,
    /// and is measured from when the Store says an object was last modified.
    async fn sweep(
        &self,
        project: &ProjectId,
        keep: &HashSet<(DocId, RevId)>,
        grace: Duration,
        dry_run: bool,
    ) -> Result<SweepReport>;
}
