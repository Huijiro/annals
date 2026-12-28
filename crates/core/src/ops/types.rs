//! The requests and responses of every operation. MCP schemas are generated from these, and
//! CLI `--json` output is the same JSON (spec §1).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::change::{Author, RevisionEnvelope};
use crate::document::{AdrStatus, Kind, Slug};
use crate::reference::{Pin, Staleness};
use crate::revision::{DocumentFrontmatter, EntryFrontmatter};
use crate::store::{DocId, ProjectId, RemovedContent, RevId, Seq, StoreId};

/// What every response says about where it came from (spec §9).
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Meta {
    pub project: ProjectId,
    pub store: StoreInfo,
    /// The last Change Log entry the answer reflects; null while the log is empty.
    pub as_of: Option<Seq>,
    pub warnings: Vec<Warning>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct StoreInfo {
    pub id: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Warning {
    pub code: WarningCode,
    pub message: String,
    /// The Document concerned, as kind/slug.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document: Option<String>,
}

impl Warning {
    pub(super) fn new(code: WarningCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            document: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WarningCode {
    /// A Repo Reference no longer matches what it was pinned to.
    Stale,
    MayBeBehind,
    /// The Change Log holds an entry this binary cannot understand.
    Halted,
    /// The Project has moved to another Store, which the User Config does not name yet.
    Moved,
    /// The Store's layout is newer than this binary, so it cannot be written.
    NewerLayout,
    UnusableCheckpoint,
    CheckpointNotWritten,
    CurrentViewNotUpdated,
    IndexNotUpdated,
    SweepFailed,
    StoreDisappeared,
    /// The Revision to erase had already been erased.
    AlreadyErased,
    /// A file that `import` was to remove is still there.
    NotRemoved,
    /// Some of the repository's own rules for finding secrets cannot be used.
    SecretRules,
    /// No search result holds every word of the query.
    PartialMatch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ReferenceOutput {
    pub path: String,
    #[serde(flatten)]
    pub staleness: Staleness,
    /// Null when the Revision was written without a checkout.
    pub pin: Option<Pin>,
}

impl ReferenceOutput {
    /// The path, with the part of the file if the reference is judged by one.
    pub fn label(&self) -> String {
        self.pin
            .as_ref()
            .map_or_else(|| self.path.clone(), Pin::label)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub struct StalenessCounts {
    pub fresh: usize,
    pub changed: usize,
    pub moved: usize,
    pub missing: usize,
    /// Cannot be checked, which is not the same as stale.
    pub unverifiable: usize,
}

// search

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchRequest {
    /// A directory inside the repository concerned, when it is not the workspace's.
    #[serde(default)]
    pub repo_path: Option<String>,
    /// Full-text terms. If nothing holds them all, a warning says so and the results hold some.
    /// Without any, the newest come first.
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub kinds: Vec<Kind>,
    /// ADR statuses; giving any leaves out everything but ADRs.
    #[serde(default)]
    pub statuses: Vec<AdrStatus>,
    /// A result must carry all of these.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Only Journal Entries written on this branch.
    #[serde(default)]
    pub branch: Option<String>,
    /// A date (2026-12-05) or an RFC 3339 time.
    #[serde(default)]
    pub since: Option<String>,
    /// A date, which includes the whole day, or an RFC 3339 time.
    #[serde(default)]
    pub until: Option<String>,
    /// Only what has a Repo Reference to this path. Use it before editing a file.
    #[serde(default)]
    pub references_path: Option<String>,
    /// Only Documents with a Repo Reference that is changed, moved or missing.
    #[serde(default)]
    pub stale_only: bool,
    #[serde(default)]
    pub include_superseded: bool,
    #[serde(default)]
    pub include_removed: bool,
    /// 20 unless given, and at most 100.
    #[serde(default)]
    pub limit: Option<u32>,
    /// `next_cursor` of the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SearchResponse {
    #[serde(flatten)]
    pub meta: Meta,
    pub results: Vec<SearchRow>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SearchRow {
    pub id: DocId,
    /// kind/slug, which every tool accepts to name the Document.
    pub document: String,
    pub kind: Kind,
    pub slug: Slug,
    pub title: String,
    pub status: Option<AdrStatus>,
    pub superseded: bool,
    pub removed: bool,
    /// Set when the result is one Journal Entry.
    pub entry: Option<RevId>,
    pub branch: Option<String>,
    #[schemars(with = "String")]
    pub at: jiff::Timestamp,
    pub tags: Vec<String>,
    pub snippet: String,
    pub staleness: StalenessCounts,
}

// read

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadRequest {
    /// A directory inside the repository concerned, when it is not the workspace's.
    #[serde(default)]
    pub repo_path: Option<String>,
    /// An id, or kind/slug such as adr/use-postgres.
    pub document: String,
    /// An earlier Revision, or for a Journal one of its Entries. The latest unless given.
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub include_removed: bool,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ReadResponse {
    #[serde(flatten)]
    pub meta: Meta,
    pub id: DocId,
    pub document: String,
    pub kind: Kind,
    pub slug: Slug,
    /// Former Slugs.
    pub aliases: Vec<Slug>,
    pub title: String,
    pub tags: Vec<String>,
    pub status: Option<AdrStatus>,
    pub superseded_by: Vec<DocId>,
    /// The reason given, while the Document is removed.
    pub removed: Option<String>,
    /// The Revision shown here. For a Journal, one Entry.
    pub revision: RevId,
    /// What `base_revision` must name to change the Document.
    pub current_revision: RevId,
    /// How many Revisions or Journal Entries there are; `history` lists them.
    pub revisions: usize,
    pub frontmatter: FrontmatterOutput,
    pub body: String,
    pub envelope: RevisionEnvelope,
    pub references: Vec<ReferenceOutput>,
    /// Set when a human has erased this Revision: its content is destroyed, so the body and
    /// references are empty because nothing is left, not because nothing was written.
    pub erased: Option<Erasure>,
}

/// The Change Log entry that erased a Revision.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Erasure {
    pub seq: Seq,
    pub by: Author,
    #[schemars(with = "String")]
    pub at: jiff::Timestamp,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum FrontmatterOutput {
    Document(DocumentFrontmatter),
    JournalEntry(EntryFrontmatter),
}

// history

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HistoryRequest {
    /// A directory inside the repository concerned, when it is not the workspace's.
    #[serde(default)]
    pub repo_path: Option<String>,
    /// An id, or kind/slug.
    pub document: String,
    /// 50 unless given, and at most 200.
    #[serde(default)]
    pub limit: Option<u32>,
    /// `next_cursor` of the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct HistoryResponse {
    #[serde(flatten)]
    pub meta: Meta,
    pub id: DocId,
    pub document: String,
    pub current_revision: RevId,
    /// Newest first.
    pub changes: Vec<HistoryItem>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct HistoryItem {
    /// The Change Log entry.
    pub seq: Seq,
    pub operation: Operation,
    /// The Revision or Journal Entry committed or erased, if the operation concerns one.
    pub revision: Option<RevId>,
    /// What changed besides the body.
    pub detail: Option<String>,
    /// The entry that has since erased the Revision this change committed.
    pub erased: Option<Seq>,
    pub envelope: RevisionEnvelope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Create,
    Revise,
    AppendJournal,
    SetAdrStatus,
    Repin,
    Remove,
    Restore,
    Erased,
    Moved,
}

// log, which only the CLI offers

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogRequest {
    /// A directory inside the repository concerned, when it is not the workspace's.
    #[serde(default)]
    pub repo_path: Option<String>,
    /// 20 unless given, and at most 1000.
    #[serde(default)]
    pub limit: Option<u32>,
    /// `next_cursor` of the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct LogResponse {
    #[serde(flatten)]
    pub meta: Meta,
    /// Newest first.
    pub changes: Vec<LogItem>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct LogItem {
    pub id: DocId,
    /// kind/slug, as the Document is named now.
    pub document: String,
    #[serde(flatten)]
    pub change: HistoryItem,
}

// export and the Index, which only the CLI offers

#[derive(Debug, Clone, Default)]
pub struct ExportRequest {
    /// A directory inside the repository concerned, when it is not the workspace's.
    pub repo_path: Option<String>,
    /// The Change Log entry to show the Project as of. The latest unless given.
    pub as_of: Option<Seq>,
}

/// The files of the Current View, or of what it was.
#[derive(Debug, Clone)]
pub struct Export {
    pub meta: Meta,
    pub files: Vec<ExportFile>,
}

#[derive(Debug, Clone)]
pub struct ExportFile {
    /// Relative, with '/' between its parts: kind/slug.md, or one file per Journal Entry.
    pub path: String,
    pub text: String,
}

#[derive(Debug, Clone, Default)]
pub struct IndexRequest {
    /// A directory inside the repository concerned, when it is not the workspace's.
    pub repo_path: Option<String>,
}

/// How far the Index has come.
#[derive(Debug, Clone)]
pub struct IndexState {
    /// `as_of` is the Index's, which may be behind `head`.
    pub meta: Meta,
    /// The last Change Log entry of the Project.
    pub head: Option<Seq>,
    pub may_be_behind: bool,
}

// brief

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BriefRequest {
    /// A directory inside the repository concerned, when it is not the workspace's.
    #[serde(default)]
    pub repo_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct BriefResponse {
    #[serde(flatten)]
    pub meta: Meta,
    pub branch: Option<String>,
    /// Markdown of at most about 2 KB.
    pub brief: String,
    pub counts: Counts,
}

/// Documents that are not removed, by Kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Counts {
    pub docs: usize,
    pub adrs: usize,
    pub journals: usize,
    /// Documents with a Repo Reference that is changed, moved or missing.
    pub stale: usize,
}

// writes

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateRequest {
    /// A directory inside the repository concerned, when it is not the workspace's.
    #[serde(default)]
    pub repo_path: Option<String>,
    /// doc or adr. Journals are created by `append_journal`.
    pub kind: Kind,
    pub title: String,
    /// Lowercase words joined by '-'. Made from the title unless given.
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Markdown. Link to repository files as [text](repo:path/to/file) to have them watched.
    pub body: String,
    /// ADRs only; proposed unless given.
    #[serde(default)]
    pub status: Option<AdrStatus>,
    /// ADRs only: the older ADR this one replaces.
    #[serde(default)]
    pub supersedes: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviseRequest {
    /// A directory inside the repository concerned, when it is not the workspace's.
    #[serde(default)]
    pub repo_path: Option<String>,
    /// An id, or kind/slug.
    pub document: String,
    /// The `current_revision` you read.
    pub base_revision: String,
    /// The whole new body. Give this or `edits`, not both.
    #[serde(default)]
    pub body: Option<String>,
    /// Applied in order to the base body; if any fails, nothing changes.
    #[serde(default)]
    pub edits: Vec<Edit>,
    #[serde(default)]
    pub title: Option<String>,
    /// Replaces all the tags.
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// A new Slug; the old one keeps working as an alias.
    #[serde(default)]
    pub slug: Option<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Edit {
    /// Replaces every occurrence of `find`, after checking how many there are.
    Replace {
        find: String,
        replace: String,
        #[serde(default = "once")]
        expected_count: usize,
    },
    /// Replaces what is under a Markdown heading, up to the next heading of the same or a
    /// higher level. The heading itself stays.
    ReplaceSection {
        /// The heading's text, optionally with its '#' marks to name the level.
        heading: String,
        content: String,
    },
}

fn once() -> usize {
    1
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppendJournalRequest {
    /// A directory inside the repository concerned, when it is not the workspace's.
    #[serde(default)]
    pub repo_path: Option<String>,
    /// A topic such as journal/release. The current branch's Journal unless given.
    #[serde(default)]
    pub journal: Option<String>,
    /// Markdown. Its first line serves as the Entry's title.
    pub body: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// The Entry this one corrects.
    #[serde(default)]
    pub corrects: Option<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetAdrStatusRequest {
    /// A directory inside the repository concerned, when it is not the workspace's.
    #[serde(default)]
    pub repo_path: Option<String>,
    /// An id, or adr/slug.
    pub document: String,
    /// The `current_revision` you read.
    pub base_revision: String,
    /// proposed can become accepted or rejected, and accepted can become deprecated.
    pub status: AdrStatus,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RepinRequest {
    /// A directory inside the repository concerned, when it is not the workspace's.
    #[serde(default)]
    pub repo_path: Option<String>,
    /// An id, or kind/slug.
    pub document: String,
    /// The `current_revision` you read.
    pub base_revision: String,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveRequest {
    /// A directory inside the repository concerned, when it is not the workspace's.
    #[serde(default)]
    pub repo_path: Option<String>,
    /// An id, or kind/slug.
    pub document: String,
    /// The `current_revision` you read.
    pub base_revision: String,
    /// One line, kept in the history.
    pub reason: String,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RestoreRequest {
    /// A directory inside the repository concerned, when it is not the workspace's.
    #[serde(default)]
    pub repo_path: Option<String>,
    /// The removed Document's id, or the kind/slug it had.
    pub document: String,
    /// A new Slug, needed when its own has been taken since.
    #[serde(default)]
    pub slug: Option<String>,
}

// Erasure and sweep, which only the CLI offers

#[derive(Debug, Clone, Default)]
pub struct EraseRequest {
    /// A directory inside the repository concerned, when it is not the workspace's.
    pub repo_path: Option<String>,
    /// An id, or kind/slug.
    pub document: String,
    /// The Revision or Journal Entry to destroy.
    pub revision: String,
    /// One line, kept in the history, so it must not repeat what is being destroyed.
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SweepRequest {
    /// A directory inside the repository concerned, when it is not the workspace's.
    pub repo_path: Option<String>,
    /// A Store named in the User Config, instead of the repository's.
    pub store: Option<String>,
    /// Only report what would be deleted.
    pub dry_run: bool,
}

#[derive(Debug, Clone, Default)]
pub struct UpgradeRequest {
    /// A directory inside the repository concerned, when it is not the workspace's.
    pub repo_path: Option<String>,
    /// A Store named in the User Config, instead of the repository's.
    pub store: Option<String>,
}

/// How a Store's layout compares with the one this binary writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpgradeStatus {
    /// Already the newest layout this binary knows: nothing was changed.
    Current,
    /// Newer than this binary knows, so only a newer annals can use it.
    NewerLayout,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpgradeResponse {
    pub store: StoreInfo,
    /// The layout the Store's marker says it has.
    pub layout_version: u32,
    /// The newest layout this binary writes.
    pub supported_layout_version: u32,
    pub status: UpgradeStatus,
}

// move, which only the CLI offers

#[derive(Debug, Clone, Default)]
pub struct MoveRequest {
    /// A directory inside the repository concerned, when it is not the workspace's.
    pub repo_path: Option<String>,
    /// A Store named in the User Config.
    pub to: String,
    /// Delete what the old Store holds of the Project, keeping its Change Log.
    pub remove_source: bool,
}

/// A handover that has happened. The User Config still has to say so.
#[derive(Debug, Clone, Serialize)]
pub struct MoveResponse {
    /// `store` is the one the Project moved to.
    #[serde(flatten)]
    pub meta: Meta,
    pub from: StoreInfo,
    /// What the User Config calls the new Store.
    pub name: String,
    /// The `moved` entry that ends the old Store's Change Log.
    pub moved_entry: Seq,
    /// Change Log entries the new Store holds, under the same numbers.
    pub entries: u64,
    /// Revisions read back from the new Store and found the same.
    pub revisions: usize,
    pub checkpoints: usize,
    /// An earlier run had already handed over.
    pub resumed: bool,
    /// What was deleted from the old Store, with `--remove-source`.
    pub removed: Option<RemovedContent>,
    /// The old Store's ID and the new one's.
    #[serde(skip)]
    pub store_ids: (StoreId, StoreId),
}

/// What sweeping a Store deleted, or in a dry run would delete.
#[derive(Debug, Clone, Serialize)]
pub struct SweepResponse {
    pub store: StoreInfo,
    pub dry_run: bool,
    pub projects: Vec<ProjectSweep>,
    /// Leftovers of interrupted writes to a local folder.
    pub staging_files: Vec<String>,
    pub warnings: Vec<Warning>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectSweep {
    pub project: ProjectId,
    /// Revisions that no Change Log entry names, or that one has erased.
    pub revisions: Vec<SweptRevision>,
    /// Checkpoints older than the latest three.
    pub checkpoints: Vec<Seq>,
    /// Why nothing of this Project was looked at.
    pub skipped: Option<String>,
    /// It was skipped because its log holds an entry this binary cannot understand.
    #[serde(skip)]
    pub halted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SweptRevision {
    pub document: DocId,
    pub revision: RevId,
}

/// What a write leaves behind.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct WriteResponse {
    #[serde(flatten)]
    pub meta: Meta,
    pub id: DocId,
    pub document: String,
    pub kind: Kind,
    pub slug: Slug,
    pub title: String,
    pub status: Option<AdrStatus>,
    pub removed: bool,
    /// The Change Log entry that committed the write.
    pub committed: Seq,
    /// The Revision or Journal Entry written, if the operation writes one.
    pub revision: Option<RevId>,
    /// The Revision or Journal Entry destroyed, by an erasure.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub erased: Option<RevId>,
    /// What `base_revision` must name for the next change.
    pub current_revision: RevId,
    /// The Repo References of the current Revision.
    pub references: Vec<ReferenceOutput>,
}

// import, which only the CLI offers

#[derive(Debug, Clone, Default)]
pub struct ImportRequest {
    /// A directory inside the repository concerned, when it is not the workspace's.
    pub repo_path: Option<String>,
    /// Files and directories of the repository.
    pub paths: Vec<String>,
    /// Import everything as this Kind. Without it, ADRs are told apart from Docs.
    pub kind: Option<Kind>,
    /// Delete the imported files once everything is committed.
    pub remove: bool,
    /// Only say what would be done.
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportResponse {
    #[serde(flatten)]
    pub meta: Meta,
    pub dry_run: bool,
    /// In the order they are written.
    pub documents: Vec<ImportItem>,
    pub skipped: Vec<SkippedSource>,
    /// The files deleted by `--remove`; on a dry run, those it would delete.
    pub removed: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportItem {
    /// The file, relative to the repository root.
    pub source: String,
    pub kind: Kind,
    /// As kind/slug.
    pub document: String,
    pub title: String,
    /// ADRs only.
    pub status: Option<AdrStatus>,
    pub aliases: Vec<Slug>,
    /// As kind/slug.
    pub supersedes: Option<String>,
    /// The links of the body that were rewritten.
    pub links: Vec<RewrittenLink>,
    /// What could not be carried over as it stood.
    pub notes: Vec<String>,
    /// Null on a dry run, as is `committed`.
    pub id: Option<DocId>,
    pub committed: Option<Seq>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RewrittenLink {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkippedSource {
    pub source: String,
    pub reason: String,
    /// The Document that already holds it, as kind/slug.
    pub document: Option<String>,
}
