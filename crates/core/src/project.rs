//! A Project in a Store: reading it, and committing changes to it under the commit rule
//! (spec §5, ADR 0006).

mod moving;

use std::collections::{BTreeMap, HashSet};
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use annals_git::{GitError, Repo, normalize_remote};
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use jiff::Timestamp;
use tokio::sync::{Mutex, MutexGuard};
use ulid::Ulid;

use crate::change::{Author, Change, ImportSource, NewJournal, RevisionEnvelope};
use crate::document::{AdrStatus, DocRef, Kind, Slug, slugify};
use crate::reference::{self, InvalidReference, Pin, RepoRef, Staleness, repo_references};
use crate::revision::{DocumentFrontmatter, EntryFrontmatter, FrontmatterError, Revision};
use crate::state::{CheckpointError, Document, ProjectState, Rejection, ReplayError};
use crate::store::{
    AppendAtomicity, AppendOutcome, Batch, Capabilities, CurrentViewChange, CurrentViewSupport,
    DocId, ENTRY_FORMAT, Entry, ProjectId, RevId, Seq, Store, StoreError, StoreId, SweepReport,
};

pub use moving::{Handover, MoveError};

pub const DEFAULT_CHECKPOINT_INTERVAL: NonZeroU64 = NonZeroU64::MIN.saturating_add(999);

const SYNC_BATCH: usize = 1000;
/// Every lost attempt means another writer committed, so only a very busy Project gets here.
const COMMIT_ATTEMPTS: u32 = 64;
const CONCURRENT_READS: usize = 16;

#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error(transparent)]
    Store(StoreError),
    #[error(transparent)]
    Rejected(#[from] Rejection),
    #[error(transparent)]
    Reference(#[from] InvalidReference),
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Replay(ReplayError),
    #[error(
        "syncing stopped before Change Log entry {seq}, which this annals cannot understand \
         ({reason}). Upgrade annals"
    )]
    Halted { seq: Seq, reason: String },
    #[error(
        "Project moved to Store {to}; update your config: map the Project to that Store in the \
         User Config (Change Log entry {seq})"
    )]
    Moved { seq: Seq, to: StoreId },
    #[error(transparent)]
    Move(#[from] MoveError),
    #[error(transparent)]
    Checkpoint(#[from] CheckpointError),
    #[error("cannot write the frontmatter: {0}")]
    Frontmatter(#[from] FrontmatterError),
    #[error("Revision {rev} of Document {doc} is damaged: {reason}. Check the Store")]
    DamagedRevision {
        doc: DocId,
        rev: RevId,
        reason: String,
    },
    #[error("Revision {rev} of Document {doc} is missing from the Store. Check the Store")]
    MissingRevision { doc: DocId, rev: RevId },
    #[error("Change Log entry {0} is missing from the Store. Check the Store")]
    MissingEntry(Seq),
    #[error(
        "Change Log entry {seq} records the erasure of Revision {rev} of Document {doc}, but its \
         content is not gone from the Store yet: {source}. Run the same erase again to finish it"
    )]
    ErasureIncomplete {
        seq: Seq,
        doc: DocId,
        rev: RevId,
        source: Box<ProjectError>,
    },
    #[error("gave up after {0} attempts because other writers kept committing first. Retry")]
    Contended(u32),
    #[error(
        "git has no identity for {}. Set one with `git config user.name` and `git config user.email`",
        .0.display()
    )]
    NoIdentity(PathBuf),
    #[error("the Change Log is full")]
    LogFull,
    #[error("a git task failed: {0}")]
    Task(#[from] tokio::task::JoinError),
}

impl From<StoreError> for ProjectError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::UnknownEntry { seq, reason } => Self::Halted { seq, reason },
            other => Self::Store(other),
        }
    }
}

impl From<ReplayError> for ProjectError {
    fn from(error: ReplayError) -> Self {
        match error {
            ReplayError::NewerFormat { seq, found } => Self::Halted {
                seq,
                reason: format!("it has format {found}"),
            },
            ReplayError::Moved { seq, to } => Self::Moved { seq, to },
            other => Self::Replay(other),
        }
    }
}

pub type Result<T> = std::result::Result<T, ProjectError>;

fn parse_revision<F>(doc: DocId, rev: RevId, bytes: &[u8]) -> Result<Revision<F>>
where
    F: serde::Serialize + serde::de::DeserializeOwned,
{
    let damaged = |reason: String| ProjectError::DamagedRevision { doc, rev, reason };
    let text = std::str::from_utf8(bytes).map_err(|error| damaged(error.to_string()))?;
    Revision::parse(text).map_err(|error| damaged(error.to_string()))
}

/// Something that went wrong without undoing what was asked for.
#[derive(Debug, thiserror::Error)]
pub enum Warning {
    #[error("the Checkpoint at entry {seq} was ignored and the whole log replayed: {reason}")]
    UnusableCheckpoint { seq: Seq, reason: CheckpointError },
    #[error("the change is committed, but no Checkpoint was written: {0}")]
    Checkpoint(#[source] ProjectError),
    #[error("the change is committed, but the Current View was not updated: {0}")]
    CurrentView(#[source] ProjectError),
    #[error(
        "the Revision had already been erased, by Change Log entry {0}, so no entry was added. \
         Its content was deleted again in case that had not finished"
    )]
    AlreadyErased(Seq),
}

/// Where syncing stopped: at an entry this binary cannot understand (ADR 0009), or at the
/// one that moved the Project away. Everything before it can still be read, and nothing can
/// be written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Halt {
    pub seq: Seq,
    pub cause: HaltCause,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HaltCause {
    Unknown { reason: String },
    Moved { to: StoreId },
}

/// Who is writing, and from which checkout. Revision Envelopes and Pins are built from this.
#[derive(Debug, Clone)]
pub struct WriteContext {
    pub author: Author,
    pub repo: Option<Repo>,
}

impl WriteContext {
    /// Writes from `repo`, as the user git is configured with there.
    pub fn from_repo(repo: Repo) -> Result<Self> {
        let identity = repo
            .user_identity()?
            .ok_or_else(|| ProjectError::NoIdentity(repo.root().to_owned()))?;
        Ok(Self {
            author: Author {
                name: identity.name,
                email: identity.email,
            },
            repo: Some(repo),
        })
    }
}

#[derive(Debug, Clone)]
pub struct NewDocument {
    pub kind: Kind,
    pub slug: Slug,
    pub title: String,
    pub tags: Vec<String>,
    pub body: String,
    /// ADRs only; proposed when not given.
    pub adr_status: Option<AdrStatus>,
    /// ADRs only.
    pub supersedes: Option<DocRef>,
}

#[derive(Debug, Clone)]
pub struct Revise {
    pub base: RevId,
    /// The whole new body.
    pub body: String,
    pub slug: Option<Slug>,
    pub title: Option<String>,
    pub tags: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default)]
pub struct NewEntry {
    /// The current branch's Journal when not given. A Slug that no Journal holds creates one.
    pub journal: Option<DocRef>,
    pub body: String,
    pub tags: Vec<String>,
    /// The Entry this one corrects.
    pub corrects: Option<RevId>,
}

#[derive(Debug)]
pub struct Committed {
    pub entry: Entry,
    /// Failures in the derived objects written after the commit.
    pub warnings: Vec<Warning>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frontmatter {
    Document(DocumentFrontmatter),
    JournalEntry(EntryFrontmatter),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceStatus {
    pub path: String,
    /// `None` when the Revision was written without a checkout.
    pub pin: Option<Pin>,
    pub staleness: Staleness,
}

/// One Revision of a Document, as read.
#[derive(Debug, Clone)]
pub struct Reading {
    pub document: Document,
    pub superseded_by: Vec<DocId>,
    /// For a Journal read without naming a Revision, its latest Entry.
    pub revision: RevId,
    /// Of the current Revision, this reflects the Document as it is now.
    pub frontmatter: Frontmatter,
    pub body: String,
    pub envelope: RevisionEnvelope,
    pub references: Vec<ReferenceStatus>,
    /// The entry that erased the Revision. The body and Repo References are then empty, and
    /// the frontmatter holds only what the Change Log still knows.
    pub erased: Option<Entry>,
    pub as_of: Seq,
}

/// What is known about a file being imported, recorded in place of who is writing and when.
#[derive(Debug, Clone)]
pub struct Provenance {
    /// From the file's git history, the only record there is.
    pub author: Author,
    pub at: Timestamp,
    /// Whether the file differed from HEAD.
    pub dirty: bool,
    pub source: ImportSource,
}

/// What git says about the checkout a change is written from.
#[derive(Debug, Clone, Default)]
struct Checkout {
    remote: Option<String>,
    branch: Option<String>,
    head: Option<String>,
    dirty: bool,
    pins: Vec<Pin>,
    imported: Option<Provenance>,
}

impl Checkout {
    fn read(repo: &Repo, references: &[RepoRef]) -> std::result::Result<Self, GitError> {
        Ok(Self {
            remote: repo
                .remote_url(None)?
                .and_then(|url| normalize_remote(&url)),
            branch: repo.current_branch()?,
            head: repo.head()?,
            dirty: repo.is_dirty(".")?,
            pins: reference::pin(repo, references)?,
            imported: None,
        })
    }

    /// Owns its arguments, so that the future stays `Send`.
    async fn of(repo: Option<Repo>, references: Vec<RepoRef>) -> Result<Self> {
        let Some(repo) = repo else {
            return Ok(Self::default());
        };
        Ok(tokio::task::spawn_blocking(move || Self::read(&repo, &references)).await??)
    }

    fn envelope(&self, author: &Author, base: Option<RevId>, pins: bool) -> RevisionEnvelope {
        let imported = self.imported.as_ref();
        RevisionEnvelope {
            author: imported.map_or(author, |from| &from.author).clone(),
            at: imported.map_or_else(Timestamp::now, |from| from.at),
            repo: self.remote.clone(),
            branch: self.branch.clone(),
            head: self.head.clone(),
            base_revision: base,
            pins: if pins { self.pins.clone() } else { Vec::new() },
            dirty: imported.map_or(self.dirty, |from| from.dirty),
            imported: imported.map(|from| from.source.clone()),
        }
    }
}

/// A change planned against one state of the Project.
struct Plan {
    change: Change,
    base: Option<RevId>,
    /// The file of the Revision the change commits, if it commits one.
    revision: Option<String>,
}

impl Plan {
    fn without_revision(change: Change, base: Option<RevId>) -> Self {
        Self {
            change,
            base,
            revision: None,
        }
    }
}

#[derive(Debug)]
pub struct Project {
    store: Arc<dyn Store>,
    id: ProjectId,
    /// `None` for a read-only Store, which cannot be probed.
    capabilities: Option<Capabilities>,
    checkpoint_interval: NonZeroU64,
    open_warning: Option<Warning>,
    /// Held across a whole commit, so one handle never races itself.
    state: Mutex<ProjectState>,
}

impl Project {
    /// A Change Log that halts replay still opens, for reading up to the halt.
    pub async fn open(store: Arc<dyn Store>, id: ProjectId) -> Result<Self> {
        let capabilities = if store.read_only() {
            None
        } else {
            Some(store.probe().await?)
        };
        Self::load(store, id, capabilities).await
    }

    /// Opens without writing anything to the Store, not even the probe's scratch object.
    /// Commits on this handle write no derived objects.
    pub async fn open_read_only(store: Arc<dyn Store>, id: ProjectId) -> Result<Self> {
        Self::load(store, id, None).await
    }

    async fn load(
        store: Arc<dyn Store>,
        id: ProjectId,
        capabilities: Option<Capabilities>,
    ) -> Result<Self> {
        let (state, open_warning) = checkpointed(store.as_ref(), &id, None).await?;
        let project = Self {
            store,
            id,
            capabilities,
            checkpoint_interval: DEFAULT_CHECKPOINT_INTERVAL,
            open_warning,
            state: Mutex::new(state),
        };
        project.sync_readable().await?;
        Ok(project)
    }

    /// Writes a Checkpoint whenever an entry's number is a multiple of `interval`.
    pub fn with_checkpoint_interval(mut self, interval: NonZeroU64) -> Self {
        self.checkpoint_interval = interval;
        self
    }

    pub fn id(&self) -> &ProjectId {
        &self.id
    }

    pub fn open_warning(&self) -> Option<&Warning> {
        self.open_warning.as_ref()
    }

    /// The state as of the last sync or commit.
    pub async fn state(&self) -> ProjectState {
        self.state.lock().await.clone()
    }

    /// Replays whatever other writers have committed, and returns the new head.
    pub async fn sync(&self) -> Result<Option<Seq>> {
        Ok(self.synced().await?.head())
    }

    /// Like [`Project::sync`], but an entry this binary cannot understand is reported rather
    /// than failing, because reads as of the entry before it are still right.
    pub async fn sync_readable(&self) -> Result<Option<Halt>> {
        match self.sync().await {
            Ok(_) => Ok(None),
            Err(ProjectError::Halted { seq, reason }) => Ok(Some(Halt {
                seq,
                cause: HaltCause::Unknown { reason },
            })),
            Err(ProjectError::Moved { seq, to }) => Ok(Some(Halt {
                seq,
                cause: HaltCause::Moved { to },
            })),
            Err(error) => Err(error),
        }
    }

    /// The state as it was once entry `seq` was committed. Fails when the log does not
    /// reach that far.
    pub async fn state_as_of(&self, seq: Seq) -> Result<ProjectState> {
        let (mut state, _) = checkpointed(self.store.as_ref(), &self.id, Some(seq)).await?;
        loop {
            let behind = seq.0.saturating_sub(state.head().map_or(0, |head| head.0));
            if behind == 0 {
                return Ok(state);
            }
            let limit = usize::try_from(behind).map_or(SYNC_BATCH, |behind| behind.min(SYNC_BATCH));
            let entries = self
                .store
                .entries_since(&self.id, state.head(), limit)
                .await?;
            if entries.is_empty() {
                return Err(ProjectError::MissingEntry(seq));
            }
            replay(&mut state, &entries)?;
        }
    }

    async fn synced(&self) -> Result<MutexGuard<'_, ProjectState>> {
        let mut state = self.state.lock().await;
        self.catch_up(&mut state).await?;
        Ok(state)
    }

    async fn catch_up(&self, state: &mut ProjectState) -> Result<()> {
        loop {
            match self
                .store
                .entries_since(&self.id, state.head(), SYNC_BATCH)
                .await
            {
                Ok(entries) => {
                    let more = entries.len() == SYNC_BATCH;
                    replay(state, &entries)?;
                    if !more {
                        return Ok(());
                    }
                }
                Err(error @ StoreError::UnknownEntry { seq, .. }) => {
                    // The failed read also dropped the entries before the unknown one.
                    let known = seq
                        .0
                        .saturating_sub(state.head().map_or(0, |head| head.0) + 1);
                    if let Ok(limit @ 1..) = usize::try_from(known) {
                        let entries = self
                            .store
                            .entries_since(&self.id, state.head(), limit)
                            .await?;
                        replay(state, &entries)?;
                    }
                    return Err(error.into());
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Syncs, plans the change against the result, and tries to take the next sequence number.
    /// Losing it to another writer starts over, so the plan is always checked against every
    /// entry before its own.
    async fn commit(
        &self,
        context: &WriteContext,
        checkout: &Checkout,
        plan: impl Fn(&ProjectState) -> Result<Plan>,
    ) -> Result<Committed> {
        let mut state = self.state.lock().await;
        for _ in 0..COMMIT_ATTEMPTS {
            self.catch_up(&mut state).await?;
            let Plan {
                change,
                base,
                revision,
            } = plan(&state)?;
            state.validate(&change)?;
            let doc = change.doc();
            let revisions: Vec<(DocId, RevId, Bytes)> = doc
                .zip(change.revision().zip(revision))
                .map(|(doc, (rev, file))| (doc, rev, Bytes::from(file)))
                .into_iter()
                .collect();
            let entry = Entry {
                format: ENTRY_FORMAT,
                seq: state.next_seq().ok_or(ProjectError::LogFull)?,
                write_id: Ulid::generate(),
                envelope: checkout.envelope(&context.author, base, !revisions.is_empty()),
                change,
            };
            let old_views = doc
                .and_then(|doc| state.document(doc))
                .map(view_files)
                .unwrap_or_default();
            // A Store that commits in one step gets the Current View in that step too.
            let view = if self.commits_views() && !matches!(entry.change, Change::Erased { .. }) {
                let mut next = state.clone();
                next.apply(&entry)?;
                match doc.and_then(|doc| next.document(doc)) {
                    Some(document) => {
                        let new = view_files(document);
                        let written = revisions.first();
                        self.view_changes(document, &old_views, &new, written)
                            .await?
                    }
                    None => Vec::new(),
                }
            } else {
                Vec::new()
            };
            let outcome = if view.is_empty() {
                self.store.append(&self.id, &entry, &revisions).await?
            } else {
                self.store
                    .append_with_view(&self.id, &entry, &revisions, &view)
                    .await?
            };
            match outcome {
                AppendOutcome::SeqTaken => continue,
                AppendOutcome::Appended => {
                    state.apply(&entry)?;
                    let warnings = self.after_commit(&state, &entry, &old_views).await;
                    return Ok(Committed { entry, warnings });
                }
            }
        }
        Err(ProjectError::Contended(COMMIT_ATTEMPTS))
    }

    pub async fn create(&self, context: &WriteContext, new: NewDocument) -> Result<Committed> {
        let checkout = Checkout::of(context.repo.clone(), repo_references(&new.body)?).await?;
        self.create_from(context, &checkout, new, &[]).await
    }

    /// [`Project::create`] for a file being imported, which may arrive with former names.
    pub async fn import_document(
        &self,
        context: &WriteContext,
        new: NewDocument,
        aliases: &[Slug],
        from: Provenance,
    ) -> Result<Committed> {
        let mut checkout = Checkout::of(context.repo.clone(), repo_references(&new.body)?).await?;
        checkout.imported = Some(from);
        self.create_from(context, &checkout, new, aliases).await
    }

    async fn create_from(
        &self,
        context: &WriteContext,
        checkout: &Checkout,
        new: NewDocument,
        aliases: &[Slug],
    ) -> Result<Committed> {
        self.commit(context, checkout, |state| {
            let supersedes = match &new.supersedes {
                Some(target) => Some(state.resolve(target)?.id),
                None => None,
            };
            let adr_status = match new.kind {
                Kind::Adr => Some(new.adr_status.unwrap_or(AdrStatus::Proposed)),
                _ => new.adr_status,
            };
            let doc = DocId::generate();
            let file = Revision {
                frontmatter: DocumentFrontmatter {
                    id: doc,
                    kind: new.kind,
                    title: new.title.clone(),
                    slug: new.slug.clone(),
                    tags: new.tags.clone(),
                    status: adr_status,
                    supersedes,
                },
                body: new.body.clone(),
            }
            .to_markdown()?;
            Ok(Plan {
                change: Change::Create {
                    doc,
                    rev: RevId::generate(),
                    kind: new.kind,
                    slug: new.slug.clone(),
                    title: new.title.clone(),
                    tags: new.tags.clone(),
                    adr_status,
                    supersedes,
                    aliases: aliases.to_vec(),
                },
                base: None,
                revision: Some(file),
            })
        })
        .await
    }

    pub async fn revise(
        &self,
        context: &WriteContext,
        target: &DocRef,
        revise: Revise,
    ) -> Result<Committed> {
        let checkout = Checkout::of(context.repo.clone(), repo_references(&revise.body)?).await?;
        self.commit(context, &checkout, |state| {
            let document = state.resolve(target)?;
            let mut frontmatter = document.frontmatter();
            if let Some(slug) = &revise.slug {
                frontmatter.slug = slug.clone();
            }
            if let Some(title) = &revise.title {
                frontmatter.title.clone_from(title);
            }
            if let Some(tags) = &revise.tags {
                frontmatter.tags.clone_from(tags);
            }
            let file = Revision {
                frontmatter,
                body: revise.body.clone(),
            }
            .to_markdown()?;
            Ok(Plan {
                change: Change::Revise {
                    doc: document.id,
                    rev: RevId::generate(),
                    base: revise.base,
                    slug: revise.slug.clone(),
                    title: revise.title.clone(),
                    tags: revise.tags.clone(),
                },
                base: Some(revise.base),
                revision: Some(file),
            })
        })
        .await
    }

    /// Appends a Journal Entry, creating the Journal if this is its first.
    pub async fn append_journal(&self, context: &WriteContext, new: NewEntry) -> Result<Committed> {
        let checkout = Checkout::of(context.repo.clone(), repo_references(&new.body)?).await?;
        self.append_from(context, &checkout, new).await
    }

    /// [`Project::append_journal`] for a file being imported.
    pub async fn import_entry(
        &self,
        context: &WriteContext,
        new: NewEntry,
        from: Provenance,
    ) -> Result<Committed> {
        let mut checkout = Checkout::of(context.repo.clone(), repo_references(&new.body)?).await?;
        checkout.imported = Some(from);
        self.append_from(context, &checkout, new).await
    }

    async fn append_from(
        &self,
        context: &WriteContext,
        checkout: &Checkout,
        new: NewEntry,
    ) -> Result<Committed> {
        // The branch, when it names the Journal, is also the title of a new one.
        let (target, branch) = match &new.journal {
            Some(target) => (target.clone(), None),
            None => {
                let branch = checkout.branch.clone().ok_or_else(|| {
                    Rejection::Invalid(
                        "there is no current branch to name the Journal after (no checkout, or a \
                         detached HEAD). Name a journal"
                            .to_owned(),
                    )
                })?;
                let slug = slugify(&branch).ok_or_else(|| {
                    Rejection::Invalid(format!(
                        "the branch {branch:?} cannot be turned into a Slug. Name a journal"
                    ))
                })?;
                (DocRef::Slug(Kind::Journal, slug), Some(branch))
            }
        };
        self.commit(context, checkout, |state| {
            let (journal, create_journal) = match (state.resolve(&target), &target) {
                (Ok(document), _) => (document.id, None),
                (Err(_), DocRef::Slug(Kind::Journal, slug)) => (
                    DocId::generate(),
                    Some(NewJournal {
                        slug: slug.clone(),
                        title: branch.clone().unwrap_or_else(|| slug.to_string()),
                    }),
                ),
                (Err(rejection), _) => return Err(rejection.into()),
            };
            let file = Revision {
                frontmatter: EntryFrontmatter {
                    journal,
                    tags: new.tags.clone(),
                    corrects: new.corrects,
                },
                body: new.body.clone(),
            }
            .to_markdown()?;
            Ok(Plan {
                change: Change::AppendJournal {
                    journal,
                    entry: RevId::generate(),
                    create_journal,
                    corrects: new.corrects,
                },
                base: None,
                revision: Some(file),
            })
        })
        .await
    }

    pub async fn set_adr_status(
        &self,
        context: &WriteContext,
        target: &DocRef,
        base: RevId,
        status: AdrStatus,
    ) -> Result<Committed> {
        let checkout = Checkout::of(context.repo.clone(), Vec::new()).await?;
        self.commit(context, &checkout, |state| {
            let doc = state.resolve(target)?.id;
            Ok(Plan::without_revision(
                Change::SetAdrStatus { doc, base, status },
                Some(base),
            ))
        })
        .await
    }

    /// Commits a Revision with the same body and new Pins.
    pub async fn repin(
        &self,
        context: &WriteContext,
        target: &DocRef,
        base: RevId,
    ) -> Result<Committed> {
        if context.repo.is_none() {
            return Err(Rejection::Invalid(
                "re-pinning needs a checkout of the repository. Run it from inside one".to_owned(),
            )
            .into());
        }
        // Checked before the body is fetched, so a bad request is reported as one.
        let doc = {
            let state = self.synced().await?;
            let doc = state.resolve(target)?.id;
            state.validate(&Change::Repin {
                doc,
                rev: RevId::generate(),
                base,
            })?;
            doc
        };
        let body = self.document_file(doc, base).await?.body;
        let checkout = Checkout::of(context.repo.clone(), repo_references(&body)?).await?;
        self.commit(context, &checkout, |state| {
            let document = state.resolve(&DocRef::Id(doc))?;
            let file = Revision {
                frontmatter: document.frontmatter(),
                body: body.clone(),
            }
            .to_markdown()?;
            Ok(Plan {
                change: Change::Repin {
                    doc,
                    rev: RevId::generate(),
                    base,
                },
                base: Some(base),
                revision: Some(file),
            })
        })
        .await
    }

    pub async fn remove(
        &self,
        context: &WriteContext,
        target: &DocRef,
        base: RevId,
        reason: &str,
    ) -> Result<Committed> {
        let checkout = Checkout::of(context.repo.clone(), Vec::new()).await?;
        self.commit(context, &checkout, |state| {
            let doc = state.resolve(target)?.id;
            Ok(Plan::without_revision(
                Change::Remove {
                    doc,
                    base,
                    reason: reason.to_owned(),
                },
                Some(base),
            ))
        })
        .await
    }

    /// Brings a removed Document back, under a new Slug if its own has been taken.
    pub async fn restore(
        &self,
        context: &WriteContext,
        doc: DocId,
        slug: Option<Slug>,
    ) -> Result<Committed> {
        let checkout = Checkout::of(context.repo.clone(), Vec::new()).await?;
        self.commit(context, &checkout, |_| {
            Ok(Plan::without_revision(
                Change::Restore {
                    doc,
                    slug: slug.clone(),
                },
                None,
            ))
        })
        .await
    }

    /// Announces many writes, which only count once [`publish`](Self::publish) succeeds.
    /// `what` completes "<project>: ".
    pub async fn hold_writes(&self, context: &WriteContext, what: &str) -> Result<()> {
        let batch = Batch {
            message: format!("{}: {what}", self.id),
            author: (context.author.name.clone(), context.author.email.clone()),
        };
        Ok(self.store.hold_writes(batch).await?)
    }

    /// See [`Store::publish`]: after a failure, this Project has to be opened again.
    pub async fn publish(&self) -> Result<()> {
        Ok(self.store.publish().await?)
    }

    /// Destroys the content of one Revision or Journal Entry (ADR 0008): commits the `erased`
    /// entry, then deletes the object and rewrites the Current View. Erasing what is already
    /// erased deletes again, which finishes an erasure that failed after its commit.
    pub async fn erase(
        &self,
        context: &WriteContext,
        target: &DocRef,
        rev: RevId,
        reason: Option<&str>,
    ) -> Result<Committed> {
        let checkout = Checkout::of(context.repo.clone(), Vec::new()).await?;
        let (doc, earlier) = {
            let state = self.synced().await?;
            let document = state.resolve(target)?;
            (document.id, document.erased(rev))
        };
        let committed = match earlier {
            Some(seq) => Committed {
                entry: self.entry(seq).await?,
                warnings: vec![Warning::AlreadyErased(seq)],
            },
            None => {
                self.commit(context, &checkout, |_| {
                    Ok(Plan::without_revision(
                        Change::Erased {
                            doc,
                            rev,
                            reason: reason.map(str::to_owned),
                        },
                        None,
                    ))
                })
                .await?
            }
        };
        match self.destroy(doc, rev).await {
            Ok(()) => Ok(committed),
            Err(source) => Err(ProjectError::ErasureIncomplete {
                seq: committed.entry.seq,
                doc,
                rev,
                source: Box::new(source),
            }),
        }
    }

    /// Removes what an erased Revision said from the Store. The Current View goes first: a
    /// Store that keeps history drops it along with the Revision, so nothing may still hold
    /// the content by then.
    async fn destroy(&self, doc: DocId, rev: RevId) -> Result<()> {
        self.clear_views_of(doc, rev).await?;
        Ok(self.store.erase_revision(&self.id, doc, rev).await?)
    }

    async fn clear_views_of(&self, doc: DocId, rev: RevId) -> Result<()> {
        if !self.writes_views() {
            return Ok(());
        }
        let mut state = self.state.lock().await;
        match self.catch_up(&mut state).await {
            // A move that came right after the erasure leaves the state with it applied.
            Ok(()) | Err(ProjectError::Moved { .. }) => {}
            Err(error) => return Err(error),
        }
        let Some(document) = state.document(doc) else {
            return Ok(());
        };
        let current = view_files(document);
        // An earlier rewrite may have failed and left the content under any name the Document
        // has had, so those are cleared too, unless another Document holds the name now.
        let stale: BTreeMap<String, RevId> = document
            .slugs()
            .filter(|slug| {
                state
                    .by_slug(document.kind, slug)
                    .is_none_or(|holder| holder.id == doc)
            })
            .map(|slug| (view_path(document.kind, slug, rev), rev))
            .collect();
        self.write_views(document, &stale, &current).await
    }

    /// Deletes what the Change Log does not need: Revisions it never named or has erased, once
    /// older than `grace`, old staging files and surplus Checkpoints. With `dry_run`, only
    /// reports them. A log that cannot be read to its end is not swept, because entries past
    /// the halt may name Revisions that would look unused.
    pub async fn sweep(&self, grace: Duration, dry_run: bool) -> Result<SweepReport> {
        let mut state = self.state.lock().await;
        match self.catch_up(&mut state).await {
            // Nothing can follow `moved`, so the log is known to its end.
            Ok(()) | Err(ProjectError::Moved { .. }) => {}
            Err(error) => return Err(error),
        }
        let keep: HashSet<(DocId, RevId)> = state
            .documents()
            .flat_map(|document| {
                document
                    .revisions
                    .iter()
                    .filter(|record| record.erased.is_none())
                    .map(|record| (document.id, record.rev))
            })
            .collect();
        drop(state);
        Ok(self.store.sweep(&self.id, &keep, grace, dry_run).await?)
    }

    /// The entry that erased the Revision, as of the last sync. Asked of the newest state even
    /// when an older one is being shown, because the content is gone for every one of them.
    async fn erasure(&self, doc: DocId, rev: RevId) -> Option<Seq> {
        self.state.lock().await.document(doc)?.erased(rev)
    }

    /// Syncs, then reads the current Revision, or the one named. Staleness is judged against
    /// `repo`.
    pub async fn read(
        &self,
        target: &DocRef,
        revision: Option<RevId>,
        repo: Option<&Repo>,
    ) -> Result<Reading> {
        self.sync_readable().await?;
        self.read_synced(target, revision, repo).await
    }

    /// [`Project::read`] as of the last sync, for callers that decide when to sync.
    pub async fn read_synced(
        &self,
        target: &DocRef,
        revision: Option<RevId>,
        repo: Option<&Repo>,
    ) -> Result<Reading> {
        let found = Found::in_state(&*self.state.lock().await, target)?;
        self.reading(found, revision, repo).await
    }

    /// [`Project::read_synced`] as of another state, such as one from
    /// [`Project::state_as_of`].
    pub async fn read_in(
        &self,
        state: &ProjectState,
        target: &DocRef,
        revision: Option<RevId>,
        repo: Option<&Repo>,
    ) -> Result<Reading> {
        let found = Found::in_state(state, target)?;
        self.reading(found, revision, repo).await
    }

    async fn reading(
        &self,
        found: Found,
        revision: Option<RevId>,
        repo: Option<&Repo>,
    ) -> Result<Reading> {
        let Found {
            document,
            superseded_by,
            as_of,
        } = found;
        let rev = revision.unwrap_or(document.current);
        let record = document.revision(rev).ok_or_else(|| Rejection::NotFound {
            what: format!("Revision {rev} of Document {}", document.id),
        })?;
        let committed = self.entry(record.seq).await?;
        let mut erased = match record.erased {
            Some(seq) => Some(seq),
            None => self.erasure(document.id, rev).await,
        };
        let mut content = None;
        if erased.is_none() {
            match self.content(&document, rev).await {
                Ok(found) => content = Some(found),
                // Another process may have erased it since the last sync.
                Err(error @ ProjectError::MissingRevision { .. }) => {
                    let halt = self.sync_readable().await?;
                    erased = self.erasure(document.id, rev).await;
                    if erased.is_none() {
                        return Err(moved_away(halt).unwrap_or(error));
                    }
                }
                Err(error) => return Err(error),
            }
        }
        let (frontmatter, body) = content.unwrap_or_else(|| {
            let frontmatter = match &committed.change {
                Change::AppendJournal {
                    journal, corrects, ..
                } => Frontmatter::JournalEntry(EntryFrontmatter {
                    journal: *journal,
                    tags: Vec::new(),
                    corrects: *corrects,
                }),
                _ => Frontmatter::Document(document.frontmatter()),
            };
            (frontmatter, String::new())
        });
        let erased = match erased {
            Some(seq) => Some(self.entry(seq).await?),
            None => None,
        };
        let envelope = committed.envelope;
        let references = repo_references(&body)?;
        let pins = envelope.pins.clone();
        let repo = repo.cloned();
        let references =
            tokio::task::spawn_blocking(move || statuses(repo.as_ref(), &references, &pins))
                .await??;
        Ok(Reading {
            document,
            superseded_by,
            revision: rev,
            frontmatter,
            body,
            envelope,
            references,
            erased,
            as_of,
        })
    }

    /// The frontmatter and body of a Revision of the Document.
    async fn content(&self, document: &Document, rev: RevId) -> Result<(Frontmatter, String)> {
        if document.kind == Kind::Journal {
            let file: Revision<EntryFrontmatter> = self.revision_file(document.id, rev).await?;
            return Ok((Frontmatter::JournalEntry(file.frontmatter), file.body));
        }
        let file = self.document_file(document.id, rev).await?;
        // Status changes and restores alter a Document without writing a Revision.
        let frontmatter = if rev == document.current {
            document.frontmatter()
        } else {
            file.frontmatter
        };
        Ok((Frontmatter::Document(frontmatter), file.body))
    }

    /// Every Change Log entry about a Document, oldest first.
    pub async fn history(&self, target: &DocRef) -> Result<Vec<Entry>> {
        self.sync_readable().await?;
        let seqs = self.state.lock().await.resolve(target)?.entries.clone();
        self.entries(&seqs).await
    }

    /// The Change Log entries with these numbers, in the order given.
    pub async fn entries(&self, seqs: &[Seq]) -> Result<Vec<Entry>> {
        // Building the futures first, rather than inside the stream, keeps this one `Send`.
        let reads: Vec<_> = seqs.iter().map(|&seq| self.entry(seq)).collect();
        futures::stream::iter(reads)
            .buffered(CONCURRENT_READS)
            .try_collect()
            .await
    }

    async fn entry(&self, seq: Seq) -> Result<Entry> {
        self.store
            .entry(&self.id, seq)
            .await?
            .ok_or(ProjectError::MissingEntry(seq))
    }

    async fn revision_file<F>(&self, doc: DocId, rev: RevId) -> Result<Revision<F>>
    where
        F: serde::Serialize + serde::de::DeserializeOwned,
    {
        let bytes = self
            .store
            .revision(&self.id, doc, rev)
            .await?
            .ok_or(ProjectError::MissingRevision { doc, rev })?;
        parse_revision(doc, rev, &bytes)
    }

    async fn document_file(&self, doc: DocId, rev: RevId) -> Result<Revision<DocumentFrontmatter>> {
        self.revision_file(doc, rev).await
    }

    /// Writes the derived objects. The commit stands whatever happens here.
    async fn after_commit(
        &self,
        state: &ProjectState,
        entry: &Entry,
        old_views: &BTreeMap<String, RevId>,
    ) -> Vec<Warning> {
        let mut warnings = Vec::new();
        if entry.seq.0 % self.checkpoint_interval == 0
            && let Err(error) = self.write_checkpoint(state, entry.seq).await
        {
            warnings.push(Warning::Checkpoint(error));
        }
        // An erasure rewrites its views itself, before deleting the content, and fails if it
        // cannot.
        if self.writes_views()
            && !self.commits_views()
            && !matches!(entry.change, Change::Erased { .. })
            && let Some(document) = entry.change.doc().and_then(|doc| state.document(doc))
            && let Err(error) = self
                .write_views(document, old_views, &view_files(document))
                .await
        {
            warnings.push(Warning::CurrentView(error));
        }
        warnings
    }

    async fn write_checkpoint(&self, state: &ProjectState, seq: Seq) -> Result<()> {
        let bytes = state.to_checkpoint()?;
        Ok(self.store.put_checkpoint(&self.id, seq, bytes).await?)
    }

    fn writes_views(&self) -> bool {
        self.capabilities
            .as_ref()
            .is_some_and(|c| c.current_view == CurrentViewSupport::ClientWrites)
    }

    fn commits_views(&self) -> bool {
        self.writes_views()
            && self
                .capabilities
                .as_ref()
                .is_some_and(|c| c.append_atomicity == AppendAtomicity::SingleStep)
    }

    /// `old` is what the Document's views were before the change, `new` what they are now.
    async fn write_views(
        &self,
        document: &Document,
        old: &BTreeMap<String, RevId>,
        new: &BTreeMap<String, RevId>,
    ) -> Result<()> {
        let changes = self.view_changes(document, old, new, None).await?;
        Ok(self.store.write_current_view(&self.id, &changes).await?)
    }

    /// `written` is a Revision that is about to be committed, so the Store does not have it.
    async fn view_changes(
        &self,
        document: &Document,
        old: &BTreeMap<String, RevId>,
        new: &BTreeMap<String, RevId>,
        written: Option<&(DocId, RevId, Bytes)>,
    ) -> Result<Vec<CurrentViewChange>> {
        let mut changes: Vec<CurrentViewChange> = old
            .keys()
            .filter(|path| !new.contains_key(*path))
            .map(|path| CurrentViewChange::Delete { path: path.clone() })
            .collect();
        // A Journal Entry never changes, so only the files that are new need writing. That
        // keeps an append from reading the whole Journal.
        let puts: Vec<_> = new
            .iter()
            .filter(|(path, _)| document.kind != Kind::Journal || !old.contains_key(*path))
            .map(|(path, rev)| self.view_file(document, path.clone(), *rev, written))
            .collect();
        let puts: Vec<(String, String)> = futures::stream::iter(puts)
            .buffered(CONCURRENT_READS)
            .try_collect()
            .await?;
        changes.extend(puts.into_iter().map(|(path, text)| CurrentViewChange::Put {
            path,
            bytes: text.into(),
        }));
        Ok(changes)
    }

    /// Every file of the Current View as `state` has it: its path and its Markdown.
    pub async fn view(&self, state: &ProjectState) -> Result<Vec<(String, String)>> {
        let mut shown = Vec::new();
        for document in state.documents() {
            for (path, rev) in view_files(document) {
                if self.erasure(document.id, rev).await.is_none() {
                    shown.push((document, path, rev));
                }
            }
        }
        let files: Vec<_> = shown
            .into_iter()
            .map(|(document, path, rev)| self.view_file(document, path, rev, None))
            .collect();
        match futures::stream::iter(files)
            .buffered(CONCURRENT_READS)
            .try_collect()
            .await
        {
            Err(error @ ProjectError::MissingRevision { .. }) => {
                Err(moved_away(self.sync_readable().await?).unwrap_or(error))
            }
            done => done,
        }
    }

    async fn view_file(
        &self,
        document: &Document,
        path: String,
        rev: RevId,
        written: Option<&(DocId, RevId, Bytes)>,
    ) -> Result<(String, String)> {
        let written = written
            .filter(|(doc, of, _)| *doc == document.id && *of == rev)
            .map(|(_, _, bytes)| bytes);
        let text = if document.kind == Kind::Journal {
            match written {
                Some(bytes) => parse_revision::<EntryFrontmatter>(document.id, rev, bytes)?,
                None => self.revision_file(document.id, rev).await?,
            }
            .to_markdown()?
        } else {
            let file = match written {
                Some(bytes) => parse_revision(document.id, rev, bytes)?,
                None => self.document_file(document.id, rev).await?,
            };
            Revision {
                frontmatter: document.frontmatter(),
                body: file.body,
            }
            .to_markdown()?
        };
        Ok((path, text))
    }
}

/// The state the newest usable Checkpoint holds, no later than `limit` if one is given, or
/// the empty state.
async fn checkpointed(
    store: &dyn Store,
    id: &ProjectId,
    limit: Option<Seq>,
) -> Result<(ProjectState, Option<Warning>)> {
    let newest = store
        .checkpoints(id)
        .await?
        .into_iter()
        .rfind(|&seq| limit.is_none_or(|limit| seq <= limit));
    let Some(seq) = newest else {
        return Ok((ProjectState::default(), None));
    };
    let Some(bytes) = store.checkpoint(id, seq).await? else {
        return Ok((ProjectState::default(), None));
    };
    let loaded = ProjectState::from_checkpoint(&bytes).and_then(|loaded| {
        if loaded.head() == Some(seq) {
            Ok(loaded)
        } else {
            Err(CheckpointError::Invalid(
                "it describes a different entry".to_owned(),
            ))
        }
    });
    Ok(match loaded {
        Ok(loaded) => (loaded, None),
        Err(reason) => (
            ProjectState::default(),
            Some(Warning::UnusableCheckpoint { seq, reason }),
        ),
    })
}

/// A Document as one state of the Project has it.
struct Found {
    document: Document,
    superseded_by: Vec<DocId>,
    as_of: Seq,
}

impl Found {
    fn in_state(state: &ProjectState, target: &DocRef) -> Result<Self> {
        let document = state.resolve(target)?.clone();
        let superseded_by = state.superseded_by(document.id);
        let as_of = state.head().ok_or_else(|| Rejection::NotFound {
            what: format!("Document {target}"),
        })?;
        Ok(Self {
            document,
            superseded_by,
            as_of,
        })
    }
}

/// A Revision that is gone from a Store the Project has left was removed by the move, which
/// says more than that it is missing.
fn moved_away(halt: Option<Halt>) -> Option<ProjectError> {
    match halt {
        Some(Halt {
            seq,
            cause: HaltCause::Moved { to },
        }) => Some(ProjectError::Moved { seq, to }),
        _ => None,
    }
}

fn replay(state: &mut ProjectState, entries: &[Entry]) -> Result<()> {
    for entry in entries {
        state.apply(entry)?;
    }
    Ok(())
}

/// The Current View files of a Document, each with the Revision it shows: one per Journal
/// Entry, and otherwise one for the Document. Removed Documents and erased content have none.
fn view_files(document: &Document) -> BTreeMap<String, RevId> {
    if document.removed.is_some() {
        return BTreeMap::new();
    }
    document
        .revisions
        .iter()
        .filter(|record| document.kind == Kind::Journal || record.rev == document.current)
        .filter(|record| record.erased.is_none())
        .map(|record| {
            let path = view_path(document.kind, &document.slug, record.rev);
            (path, record.rev)
        })
        .collect()
}

/// Where the Current View shows a Revision of a Document called `slug`.
fn view_path(kind: Kind, slug: &Slug, rev: RevId) -> String {
    if kind == Kind::Journal {
        let at = view_stamp(rev);
        format!("{kind}/{slug}/{at}-{rev}.md")
    } else {
        format!("{kind}/{slug}.md")
    }
}

/// When a Revision was made, which its id begins with, in a form every filesystem accepts.
fn view_stamp(rev: RevId) -> String {
    Timestamp::try_from(rev.0.datetime()).map_or_else(
        // Only an id from beyond the year 9999 gets here, and a number still names it.
        |_| rev.0.timestamp_ms().to_string(),
        |at| at.strftime("%Y%m%dT%H%M%SZ").to_string(),
    )
}

fn statuses(
    repo: Option<&Repo>,
    references: &[RepoRef],
    pins: &[Pin],
) -> std::result::Result<Vec<ReferenceStatus>, GitError> {
    let mut statuses: Vec<ReferenceStatus> = Vec::new();
    for found in references {
        let pin = reference::pin_of(pins, found);
        if statuses
            .iter()
            .any(|status| status.path == found.path && status.pin.as_ref() == pin)
        {
            continue;
        }
        statuses.push(ReferenceStatus {
            path: found.path.clone(),
            staleness: match pin {
                Some(pin) => reference::staleness(repo, pin)?,
                None => Staleness::Unverifiable,
            },
            pin: pin.cloned(),
        });
    }
    Ok(statuses)
}
