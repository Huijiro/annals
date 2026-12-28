//! The Index in SQLite with FTS5, one database per Project, shared by every process on the
//! machine. It follows the rules in docs/research/index-engine.md, "Several processes sharing
//! one Index".
//!
//! Every searchable Revision is one *hit*: the latest Revision of each Document, and each
//! Journal Entry. Which Revision a hit holds follows the Change Log exactly, up to the cursor.
//! A Document's metadata comes from the `ProjectState` given to `catch_up`, so while a
//! catch-up is between batches it may be newer than the cursor.
//!
//! An erased Journal Entry has no hit, and an erased current Revision (of a frozen ADR) a hit
//! with no body, so the Document is still found by name. Applying an `erased` entry also
//! scrubs the text from the database's files (ADR 0008).
//!
//! Search cursors are rejected, not kept stable: one is only valid while the Index is still
//! "as of" the entry it was at when the cursor was made.

use std::collections::{BTreeMap, HashSet};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt};
use jiff::Timestamp;
use rusqlite::types::Type;
use rusqlite::{
    Connection, ErrorCode, OptionalExtension, ToSql, Transaction, TransactionBehavior, params,
};
use ulid::Ulid;

use super::{
    CatchUp, Index, IndexError, SearchHit, SearchPage, SearchQuery, identifier_words,
    words_of_identifiers,
};
use crate::change::Change;
use crate::document::{AdrStatus, Kind, Slug};
use crate::reference::Pin;
use crate::revision::{DocumentFrontmatter, EntryFrontmatter, Revision};
use crate::state::{Document, ProjectState};
use crate::store::{DocId, Entry, ProjectId, RevId, Seq, Store, StoreError, StoreId};

/// Raise it whenever the tables or what goes into them change; older Indexes are then rebuilt.
const SCHEMA_VERSION: i64 = 2;

const BATCH: NonZeroUsize = NonZeroUsize::MIN.saturating_add(999);
const CONCURRENT_READS: usize = 16;
/// Short, because a catch-up that cannot write answers from the Index as it stands.
const BUSY_TIMEOUT: Duration = Duration::from_secs(1);
/// The busy timeout does not cover every way opening a shared database can fail.
const RETRY_FOR: Duration = Duration::from_secs(5);
const RETRY_PAUSE: Duration = Duration::from_millis(20);
const SNIPPET_CHARS: usize = 200;

// `hits.rev = docs.rev` picks out a Document's current Revision; for a Journal, its latest
// Entry. The rowid of a hit is also the rowid of its text in `search`, whose `words` are those
// that the identifiers in the body are made of.
const SCHEMA: &str = "
CREATE TABLE meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);
INSERT INTO meta (key, value) VALUES ('cursor', 0);
CREATE TABLE docs (
    doc        TEXT PRIMARY KEY,
    kind       TEXT NOT NULL,
    slug       TEXT NOT NULL,
    aliases    TEXT NOT NULL,
    title      TEXT NOT NULL,
    adr_status TEXT,
    superseded INTEGER NOT NULL,
    removed    INTEGER NOT NULL,
    rev        TEXT NOT NULL
);
CREATE TABLE hits (
    id     INTEGER PRIMARY KEY,
    doc    TEXT NOT NULL,
    rev    TEXT NOT NULL,
    branch TEXT,
    at     TEXT NOT NULL,
    tags   TEXT NOT NULL,
    pins   TEXT NOT NULL,
    UNIQUE (doc, rev)
);
CREATE INDEX hits_at ON hits (at);
CREATE TABLE refs (
    path TEXT NOT NULL,
    hit  INTEGER NOT NULL,
    PRIMARY KEY (path, hit)
) WITHOUT ROWID;
CREATE INDEX refs_hit ON refs (hit);
CREATE VIRTUAL TABLE search USING fts5 (
    title, names, body, words,
    tokenize = \"porter unicode61 remove_diacritics 2 tokenchars '_'\"
);
";

#[derive(Debug)]
pub struct SqliteIndex {
    connection: Arc<Mutex<Connection>>,
    project: ProjectId,
    batch: NonZeroUsize,
    /// Whether the last catch-up could not finish.
    behind: AtomicBool,
}

impl SqliteIndex {
    /// Where a Project's Index lives: `<cache>/annals/index/<store-id>/<project>.db`, with
    /// `<cache>` being `$XDG_CACHE_HOME` or `~/.cache`. Each `/` of the Project id is written
    /// as `%2F`; a Project id cannot contain `%`, so no two ids share a file.
    pub fn default_path(store: StoreId, project: &ProjectId) -> Result<PathBuf, IndexError> {
        path_in(
            env::var_os("XDG_CACHE_HOME"),
            env::home_dir(),
            store,
            project,
        )
    }

    /// Opens or creates the Index of `project` at `path`.
    pub async fn open(path: impl Into<PathBuf>, project: ProjectId) -> Result<Self, IndexError> {
        let path = path.into();
        let connection = blocking(move || {
            let failed = |reason: String| IndexError::Open {
                path: path.display().to_string(),
                reason,
            };
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(|error| failed(error.to_string()))?;
            }
            retry_busy(|| connect(&path)).map_err(|failure| match failure.into_index_error() {
                corrupt @ IndexError::Corrupt(_) => corrupt,
                other => failed(other.to_string()),
            })
        })
        .await?;
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
            project,
            batch: BATCH,
            behind: AtomicBool::new(false),
        })
    }

    /// How many Change Log entries each transaction applies.
    pub fn with_batch_size(mut self, batch: NonZeroUsize) -> Self {
        self.batch = batch;
        self
    }

    /// Carries the Index at `from` over to `to`, for a Project that moved to a Store with the
    /// same entries, and empties the old one, which would never hear of a later erasure. An
    /// Index already at `to` is kept. Returns whether there was one to carry over.
    pub async fn adopt(from: &Path, to: &Path, project: ProjectId) -> Result<bool, IndexError> {
        if !from.exists() {
            return Ok(false);
        }
        let old = Self::open(from, project).await?;
        let carried = !to.exists();
        if carried {
            let to = to.to_owned();
            let mut staging = OsString::from(&to);
            staging.push(format!(".moving-{}", std::process::id()));
            let staging = PathBuf::from(staging);
            let failed = {
                let path = to.display().to_string();
                move |reason: String| IndexError::Open {
                    path: path.clone(),
                    reason,
                }
            };
            old.with_connection(move |connection| {
                let parent = to
                    .parent()
                    .ok_or_else(|| failed("no directory".to_owned()))?;
                fs::create_dir_all(parent).map_err(|error| failed(error.to_string()))?;
                let target = staging
                    .to_str()
                    .ok_or_else(|| failed("the path is not UTF-8".to_owned()))?;
                // A consistent copy even while other processes write, unlike copying files.
                connection
                    .execute("VACUUM INTO ?1", [target])
                    .map_err(database)?;
                fs::rename(&staging, &to).map_err(|error| failed(error.to_string()))
            })
            .await??;
        }
        old.rebuild().await?;
        Ok(carried)
    }

    /// Empties the Index, inside the database because other processes may have it open. The
    /// next `catch_up` fills it again.
    pub async fn rebuild(&self) -> Result<(), IndexError> {
        self.with_connection(|connection| {
            retry_busy(|| {
                let transaction =
                    connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                reset(&transaction)?;
                Ok(transaction.commit()?)
            })
        })
        .await?
        .map_err(Failure::into_index_error)
    }

    /// Runs `work` on a blocking thread with the connection.
    async fn with_connection<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> T + Send + 'static,
    ) -> Result<T, IndexError> {
        let connection = self.connection.clone();
        // A panic while it was held has already rolled its transaction back.
        blocking(move || {
            Ok(work(
                &mut connection.lock().unwrap_or_else(PoisonError::into_inner),
            ))
        })
        .await
    }

    async fn apply_up_to(
        &self,
        store: &dyn Store,
        state: &ProjectState,
    ) -> Result<CatchUp, IndexError> {
        let mut progress = CatchUp {
            as_of: None,
            applied: 0,
            may_be_behind: false,
        };
        let mut cursor = match self.with_connection(|c| read_cursor(c)).await? {
            Ok(cursor) => cursor,
            Err(error) if is_busy(&error) => {
                progress.may_be_behind = true;
                return Ok(progress);
            }
            Err(error) => return Err(database(error)),
        };
        loop {
            progress.as_of = seq_of(cursor);
            // Also finishes a scrub that another reader prevented last time.
            self.with_connection(scrub)
                .await?
                .map_err(Failure::into_index_error)?;
            let pending = state.head().map_or(0, |head| head.0.saturating_sub(cursor));
            if pending == 0 {
                return Ok(progress);
            }
            let limit = usize::try_from(pending)
                .map_or(self.batch.get(), |pending| pending.min(self.batch.get()));
            let entries = store
                .entries_since(&self.project, seq_of(cursor), limit)
                .await?;
            if entries.is_empty() {
                return Err(
                    StoreError::NotFound(format!("the Change Log entry after {cursor}")).into(),
                );
            }
            let batch = self.prepare(store, state, &entries).await?;
            match self.with_connection(move |c| apply(c, &batch)).await? {
                Ok(applied) => {
                    cursor = applied.cursor;
                    progress.applied += applied.entries;
                }
                Err(failure) if failure.is_busy() => {
                    progress.may_be_behind = true;
                    return Ok(progress);
                }
                Err(failure) => return Err(failure.into_index_error()),
            }
        }
    }

    /// Gathers everything a run of entries changes, so that no transaction waits on the Store.
    async fn prepare(
        &self,
        store: &dyn Store,
        state: &ProjectState,
        entries: &[Entry],
    ) -> Result<Batch, IndexError> {
        let mut touched: BTreeMap<DocId, (&Document, Seq, Vec<&Entry>)> = BTreeMap::new();
        let mut erased: BTreeMap<DocId, Vec<(Seq, RevId)>> = BTreeMap::new();
        for entry in entries {
            // `moved` is about no Document, and changes nothing the Index holds.
            let Some(id) = entry.change.doc() else {
                continue;
            };
            let document = state.document(id).ok_or_else(|| {
                IndexError::Database(format!(
                    "Change Log entry {} names Document {id}, which the Project state lacks",
                    entry.seq
                ))
            })?;
            let (_, last, revisions) = touched
                .entry(id)
                .or_insert_with(|| (document, entry.seq, Vec::new()));
            *last = entry.seq;
            if let Change::Erased { rev, .. } = &entry.change {
                erased.entry(id).or_default().push((entry.seq, *rev));
            }
            if entry.change.revision().is_some() {
                // Only a Journal keeps its earlier Revisions searchable.
                if document.kind != Kind::Journal {
                    revisions.clear();
                }
                revisions.push(entry);
            }
        }

        let reads: Vec<_> = touched
            .values()
            .flat_map(|(document, _, revisions)| {
                revisions
                    .iter()
                    .map(|entry| self.new_hit(store, state, document, entry))
            })
            .collect();
        let hits: Vec<Option<(DocId, NewHit)>> = futures::stream::iter(reads)
            .buffered(CONCURRENT_READS)
            .try_collect()
            .await?;
        let mut hits_by_doc: BTreeMap<DocId, Vec<NewHit>> = BTreeMap::new();
        for (doc, hit) in hits.into_iter().flatten() {
            hits_by_doc.entry(doc).or_default().push(hit);
        }

        // `superseded_by` scans every Document, so it is only asked about ones that are named.
        let named: HashSet<DocId> = state.documents().filter_map(|d| d.supersedes).collect();
        let superseded = |id| named.contains(&id) && !state.superseded_by(id).is_empty();
        let docs = touched
            .into_values()
            .map(|(document, last, _)| DocUpdate {
                last,
                id: document.id,
                kind: document.kind,
                slug: document.slug.clone(),
                aliases: document.aliases.iter().cloned().collect(),
                title: document.title.clone(),
                adr_status: document.adr_status,
                removed: document.removed.is_some(),
                superseded: superseded(document.id),
                older: document.supersedes.map(|older| (older, superseded(older))),
                hits: hits_by_doc.remove(&document.id).unwrap_or_default(),
                erased: erased.remove(&document.id).unwrap_or_default(),
            })
            .collect();
        Ok(Batch {
            entries: entries.iter().map(|entry| entry.seq).collect(),
            docs,
        })
    }

    /// The hit of the Revision that `entry` committed; none for an erased Journal Entry.
    async fn new_hit(
        &self,
        store: &dyn Store,
        state: &ProjectState,
        document: &Document,
        entry: &Entry,
    ) -> Result<Option<(DocId, NewHit)>, IndexError> {
        let doc = document.id;
        let rev = entry.change.revision().ok_or_else(|| {
            IndexError::Database(format!("Change Log entry {} has no Revision", entry.seq))
        })?;
        let journal = document.kind == Kind::Journal;
        let content = if document.erased(rev).is_some() {
            None
        } else {
            match store.revision(&self.project, doc, rev).await? {
                Some(bytes) => Some(parse_content(document, rev, &bytes)?),
                // Erased by an entry newer than the state this catch-up works from.
                None if self.erased_since(store, state.head(), doc, rev).await? => None,
                None => {
                    return Err(
                        StoreError::NotFound(format!("Revision {rev} of Document {doc}")).into(),
                    );
                }
            }
        };
        let (tags, body, pins) = match content {
            Some((tags, body)) => (tags, body, entry.envelope.pins.clone()),
            None if journal => return Ok(None),
            None => (document.tags.clone(), String::new(), Vec::new()),
        };
        Ok(Some((
            doc,
            NewHit {
                seq: entry.seq,
                rev,
                branch: entry.envelope.branch.clone().filter(|_| journal),
                at: entry.envelope.at,
                tags,
                pins,
                body,
            },
        )))
    }

    /// Whether an entry after `head` erased the Revision.
    async fn erased_since(
        &self,
        store: &dyn Store,
        mut head: Option<Seq>,
        doc: DocId,
        rev: RevId,
    ) -> Result<bool, IndexError> {
        loop {
            let entries = store
                .entries_since(&self.project, head, self.batch.get())
                .await?;
            let Some(last) = entries.last() else {
                return Ok(false);
            };
            if entries.iter().any(|entry| {
                matches!(entry.change, Change::Erased { doc: of, rev: gone, .. }
                    if of == doc && gone == rev)
            }) {
                return Ok(true);
            }
            head = Some(last.seq);
        }
    }
}

/// The tags and body of a Revision file.
fn parse_content(
    document: &Document,
    rev: RevId,
    bytes: &[u8],
) -> Result<(Vec<String>, String), IndexError> {
    let doc = document.id;
    let damaged = |reason: String| StoreError::Corrupt {
        key: format!("revisions/{doc}/{rev}.md"),
        reason,
    };
    let text = std::str::from_utf8(bytes).map_err(|error| damaged(error.to_string()))?;
    Ok(if document.kind == Kind::Journal {
        let file = Revision::<EntryFrontmatter>::parse(text)
            .map_err(|error| damaged(error.to_string()))?;
        (file.frontmatter.tags, file.body)
    } else {
        let file = Revision::<DocumentFrontmatter>::parse(text)
            .map_err(|error| damaged(error.to_string()))?;
        (document.tags.clone(), file.body)
    })
}

#[async_trait]
impl Index for SqliteIndex {
    async fn catch_up(
        &self,
        store: &dyn Store,
        state: &ProjectState,
    ) -> Result<CatchUp, IndexError> {
        let result = self.apply_up_to(store, state).await;
        let behind = result.as_ref().map_or(true, |done| done.may_be_behind);
        self.behind.store(behind, Ordering::Relaxed);
        result
    }

    async fn search(&self, query: &SearchQuery) -> Result<SearchPage, IndexError> {
        let query = query.clone();
        let mut page = self
            .with_connection(move |connection| search(connection, &query))
            .await?
            .map_err(Failure::into_index_error)?;
        page.may_be_behind = self.behind.load(Ordering::Relaxed);
        Ok(page)
    }

    async fn referencing(&self, path: &str) -> Result<Vec<DocId>, IndexError> {
        let path = path.to_owned();
        self.with_connection(move |connection| referencing(connection, &path))
            .await?
            .map_err(database)
    }
}

/// Why work on the database stopped.
#[derive(Debug)]
enum Failure {
    Sql(rusqlite::Error),
    Index(IndexError),
}

impl Failure {
    fn is_busy(&self) -> bool {
        matches!(self, Self::Sql(error) if is_busy(error))
    }

    fn into_index_error(self) -> IndexError {
        match self {
            Self::Sql(error) => database(error),
            Self::Index(error) => error,
        }
    }
}

impl From<rusqlite::Error> for Failure {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
}

impl From<IndexError> for Failure {
    fn from(error: IndexError) -> Self {
        Self::Index(error)
    }
}

fn is_busy(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

fn database(error: rusqlite::Error) -> IndexError {
    let corrupt = matches!(
        error.sqlite_error_code(),
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
    ) || matches!(error, rusqlite::Error::FromSqlConversionFailure(..));
    if corrupt {
        IndexError::Corrupt(error.to_string())
    } else {
        IndexError::Database(error.to_string())
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, IndexError> + Send + 'static,
) -> Result<T, IndexError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| IndexError::Database(format!("a database task failed: {error}")))?
}

fn retry_busy<T>(mut attempt: impl FnMut() -> Result<T, Failure>) -> Result<T, Failure> {
    let deadline = Instant::now() + RETRY_FOR;
    loop {
        match attempt() {
            Err(failure) if failure.is_busy() && Instant::now() < deadline => {
                thread::sleep(RETRY_PAUSE);
            }
            done => return done,
        }
    }
}

fn path_in(
    cache_home: Option<OsString>,
    home: Option<PathBuf>,
    store: StoreId,
    project: &ProjectId,
) -> Result<PathBuf, IndexError> {
    let cache = cache_root(cache_home, home).ok_or_else(|| IndexError::Open {
        path: "~/.cache/annals/index".to_owned(),
        reason: "there is no home directory; set XDG_CACHE_HOME".to_owned(),
    })?;
    let file = format!("{}.db", project.as_str().replace('/', "%2F"));
    Ok(cache
        .join("annals/index")
        .join(store.to_string())
        .join(file))
}

/// The user's cache directory: `$XDG_CACHE_HOME`, or `~/.cache`.
pub(crate) fn cache_root(cache_home: Option<OsString>, home: Option<PathBuf>) -> Option<PathBuf> {
    // The XDG specification says to ignore a relative path.
    cache_home
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| home.map(|home| home.join(".cache")))
}

fn connect(path: &Path) -> Result<Connection, Failure> {
    let mut connection = Connection::open(path)?;
    connection.busy_timeout(BUSY_TIMEOUT)?;
    connection.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
    // Deleted rows are overwritten rather than left in free pages, so that erased text goes.
    connection.pragma_update_and_check(None, "secure_delete", true, |_| Ok(()))?;
    // Losing the last commits in a power cut only means catching up again.
    connection.pragma_update(None, "synchronous", "NORMAL")?;
    // Checked without the write lock first, so that a busy writer does not block opening.
    if schema_version(&connection)? != SCHEMA_VERSION {
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if schema_version(&transaction)? != SCHEMA_VERSION {
            reset(&transaction)?;
        }
        transaction.commit()?;
    }
    Ok(connection)
}

fn schema_version(connection: &Connection) -> rusqlite::Result<i64> {
    connection.pragma_query_value(None, "user_version", |row| row.get(0))
}

/// Drops whatever tables there are, of this schema or another, and creates empty ones.
fn reset(transaction: &Transaction<'_>) -> rusqlite::Result<()> {
    // Virtual tables first: dropping one takes its shadow tables with it.
    for filter in ["sql LIKE 'CREATE VIRTUAL TABLE%'", "1"] {
        let tables: Vec<String> = transaction
            .prepare(&format!(
                "SELECT name FROM sqlite_schema
                 WHERE type = 'table' AND name NOT LIKE 'sqlite!_%' ESCAPE '!' AND {filter}"
            ))?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for table in tables {
            let quoted = table.replace('"', "\"\"");
            transaction.execute_batch(&format!("DROP TABLE \"{quoted}\""))?;
        }
    }
    transaction.execute_batch(SCHEMA)?;
    transaction.pragma_update(None, "user_version", SCHEMA_VERSION)
}

/// The number of the last applied entry; 0 before any.
fn read_cursor(connection: &Connection) -> rusqlite::Result<u64> {
    connection.query_row("SELECT value FROM meta WHERE key = 'cursor'", [], |row| {
        let value: i64 = row.get(0)?;
        u64::try_from(value).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(0, Type::Integer, Box::new(error))
        })
    })
}

fn seq_of(cursor: u64) -> Option<Seq> {
    (cursor > 0).then_some(Seq(cursor))
}

/// What a run of Change Log entries does to the Index.
struct Batch {
    /// In log order.
    entries: Vec<Seq>,
    docs: Vec<DocUpdate>,
}

/// A Document that the entries are about, as the Project state has it.
struct DocUpdate {
    /// The last of the entries that is about this Document.
    last: Seq,
    id: DocId,
    kind: Kind,
    slug: Slug,
    aliases: Vec<Slug>,
    title: String,
    adr_status: Option<AdrStatus>,
    removed: bool,
    superseded: bool,
    /// The ADR this one names as superseded, and whether that one now is.
    older: Option<(DocId, bool)>,
    /// Every new Journal Entry, or the latest new Revision of another Document. Oldest first.
    hits: Vec<NewHit>,
    /// The Revisions these entries erase, each with the entry that does.
    erased: Vec<(Seq, RevId)>,
}

struct NewHit {
    seq: Seq,
    rev: RevId,
    branch: Option<String>,
    at: Timestamp,
    tags: Vec<String>,
    pins: Vec<Pin>,
    body: String,
}

struct Applied {
    cursor: u64,
    entries: u64,
}

/// Applies what is still new in `batch`. Another process may have applied some or all of it
/// since it was fetched, or rebuilt the Index; the returned cursor says where to go on from.
fn apply(connection: &mut Connection, batch: &Batch) -> Result<Applied, Failure> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if schema_version(&transaction)? != SCHEMA_VERSION {
        return Err(IndexError::Database(
            "another version of annals has rebuilt the Index; restart this one".to_owned(),
        )
        .into());
    }
    let cursor = read_cursor(&transaction)?;
    let new: Vec<Seq> = batch
        .entries
        .iter()
        .copied()
        .filter(|seq| seq.0 > cursor)
        .collect();
    let (Some(first), Some(last)) = (new.first(), new.last()) else {
        return Ok(Applied { cursor, entries: 0 });
    };
    // A gap means the Index was emptied after the entries were fetched.
    if first.0 - 1 != cursor {
        return Ok(Applied { cursor, entries: 0 });
    }
    for update in batch.docs.iter().filter(|update| update.last.0 > cursor) {
        apply_doc(&transaction, update, cursor)?;
    }
    let stored = i64::try_from(last.0)
        .map_err(|error| IndexError::Database(format!("entry {last} is too large: {error}")))?;
    transaction.execute("UPDATE meta SET value = ?1 WHERE key = 'cursor'", [stored])?;
    let erases = batch
        .docs
        .iter()
        .flat_map(|update| &update.erased)
        .any(|(seq, _)| seq.0 > cursor);
    if erases {
        // Deleted text lingers in older segments of the full-text index until they are
        // merged, and one never indexed here as current may still be in them.
        transaction.execute("INSERT INTO search (search) VALUES ('optimize')", [])?;
        transaction.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('scrub', 1)",
            [],
        )?;
    }
    transaction.commit()?;
    Ok(Applied {
        cursor: last.0,
        entries: last.0 - cursor,
    })
}

fn apply_doc(
    transaction: &Transaction<'_>,
    update: &DocUpdate,
    cursor: u64,
) -> Result<(), Failure> {
    let doc = update.id.to_string();
    let aliases = json(&update.aliases)?;
    let adr_status = update.adr_status.map(AdrStatus::as_str);
    let renamed = transaction
        .query_row(
            "SELECT title <> ?2 OR slug <> ?3 OR aliases <> ?4 FROM docs WHERE doc = ?1",
            params![doc, update.title, update.slug.as_str(), aliases],
            |row| row.get::<_, bool>(0),
        )
        .optional()?
        .unwrap_or(false);

    let hits: Vec<&NewHit> = update
        .hits
        .iter()
        .filter(|hit| hit.seq.0 > cursor)
        .collect();
    if let Some(latest) = hits.last() {
        transaction.execute(
            "INSERT INTO docs
                 (doc, kind, slug, aliases, title, adr_status, superseded, removed, rev)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT (doc) DO UPDATE SET rev = excluded.rev",
            params![
                doc,
                update.kind.as_str(),
                update.slug.as_str(),
                aliases,
                update.title,
                adr_status,
                update.superseded,
                update.removed,
                latest.rev.to_string(),
            ],
        )?;
        if update.kind != Kind::Journal {
            delete_hits(transaction, &doc)?;
        }
        for hit in &hits {
            insert_hit(transaction, &doc, update, hit)?;
        }
    }
    transaction.execute(
        "UPDATE docs SET slug = ?2, aliases = ?3, title = ?4, adr_status = ?5, superseded = ?6,
             removed = ?7
         WHERE doc = ?1",
        params![
            doc,
            update.slug.as_str(),
            aliases,
            update.title,
            adr_status,
            update.superseded,
            update.removed,
        ],
    )?;
    if renamed {
        rename_hits(transaction, &doc, update)?;
    }
    for (_, rev) in update.erased.iter().filter(|(seq, _)| seq.0 > cursor) {
        erase_hit(transaction, &doc, update.kind, *rev)?;
    }
    if let Some((older, superseded)) = update.older {
        transaction.execute(
            "UPDATE docs SET superseded = ?2 WHERE doc = ?1",
            params![older.to_string(), superseded],
        )?;
    }
    Ok(())
}

/// The searchable Slugs and tags of a hit, and the words of identifiers in its title.
fn names(update: &DocUpdate, tags: &[String]) -> String {
    let title = words_of_identifiers(&update.title);
    std::iter::once(&update.slug)
        .chain(&update.aliases)
        .map(Slug::as_str)
        .chain(tags.iter().map(String::as_str))
        .chain([title.as_str()])
        .collect::<Vec<_>>()
        .join("\n")
}

fn insert_hit(
    transaction: &Transaction<'_>,
    doc: &str,
    update: &DocUpdate,
    hit: &NewHit,
) -> Result<(), Failure> {
    transaction
        .prepare_cached(
            "INSERT INTO hits (doc, rev, branch, at, tags, pins) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?
        .execute(params![
            doc,
            hit.rev.to_string(),
            hit.branch,
            time_key(hit.at),
            json(&hit.tags)?,
            json(&hit.pins)?,
        ])?;
    let id = transaction.last_insert_rowid();
    transaction
        .prepare_cached(
            "INSERT INTO search (rowid, title, names, body, words) VALUES (?1, ?2, ?3, ?4, ?5)",
        )?
        .execute(params![
            id,
            update.title,
            names(update, &hit.tags),
            hit.body,
            words_of_identifiers(&hit.body),
        ])?;
    let mut reference =
        transaction.prepare_cached("INSERT OR IGNORE INTO refs (path, hit) VALUES (?1, ?2)")?;
    for pin in &hit.pins {
        reference.execute(params![pin.path, id])?;
    }
    Ok(())
}

fn delete_hits(transaction: &Transaction<'_>, doc: &str) -> rusqlite::Result<()> {
    for sql in [
        "DELETE FROM refs WHERE hit IN (SELECT id FROM hits WHERE doc = ?1)",
        "DELETE FROM search WHERE rowid IN (SELECT id FROM hits WHERE doc = ?1)",
        "DELETE FROM hits WHERE doc = ?1",
    ] {
        transaction.prepare_cached(sql)?.execute([doc])?;
    }
    Ok(())
}

/// Drops the text of one Revision. A Journal Entry loses its hit; another Document keeps one
/// without a body or references, if that Revision is what it shows.
fn erase_hit(
    transaction: &Transaction<'_>,
    doc: &str,
    kind: Kind,
    rev: RevId,
) -> rusqlite::Result<()> {
    let Some(id) = transaction
        .query_row(
            "SELECT id FROM hits WHERE doc = ?1 AND rev = ?2",
            params![doc, rev.to_string()],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
    else {
        return Ok(());
    };
    let statements: &[&str] = if kind == Kind::Journal {
        &[
            "DELETE FROM refs WHERE hit = ?1",
            "DELETE FROM search WHERE rowid = ?1",
            "DELETE FROM hits WHERE id = ?1",
        ]
    } else {
        &[
            "DELETE FROM refs WHERE hit = ?1",
            "UPDATE search SET body = '', words = '' WHERE rowid = ?1",
            "UPDATE hits SET pins = '[]' WHERE id = ?1",
        ]
    };
    for sql in statements {
        transaction.prepare_cached(sql)?.execute([id])?;
    }
    Ok(())
}

/// Empties the write-ahead log after an erasure, so that no old page keeps the text. While
/// another process is reading, it stays owed and the next catch-up tries again.
fn scrub(connection: &mut Connection) -> Result<(), Failure> {
    let owed = connection
        .query_row("SELECT value FROM meta WHERE key = 'scrub'", [], |row| {
            row.get::<_, i64>(0)
        })
        .optional();
    match owed {
        Ok(Some(1)) => {}
        Ok(_) => return Ok(()),
        Err(error) if is_busy(&error) => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    let blocked = connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
        row.get::<_, bool>(0)
    });
    match blocked {
        Ok(false) => match connection.execute("DELETE FROM meta WHERE key = 'scrub'", []) {
            Err(error) if !is_busy(&error) => Err(error.into()),
            _ => Ok(()),
        },
        Ok(true) => Ok(()),
        Err(error) if is_busy(&error) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Brings the searchable title and Slugs of a Document's earlier hits up to date.
fn rename_hits(
    transaction: &Transaction<'_>,
    doc: &str,
    update: &DocUpdate,
) -> Result<(), Failure> {
    let hits: Vec<(i64, Vec<String>)> = transaction
        .prepare_cached("SELECT id, tags FROM hits WHERE doc = ?1")?
        .query_map([doc], |row| Ok((row.get(0)?, from_json(row, 1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut rename =
        transaction.prepare_cached("UPDATE search SET title = ?2, names = ?3 WHERE rowid = ?1")?;
    for (id, tags) in hits {
        rename.execute(params![id, update.title, names(update, &tags)])?;
    }
    Ok(())
}

/// Fixed width, so that times sort as text.
fn time_key(at: Timestamp) -> String {
    format!("{at:.9}")
}

fn json<T: serde::Serialize + ?Sized>(value: &T) -> Result<String, IndexError> {
    serde_json::to_string(value)
        .map_err(|error| IndexError::Database(format!("cannot encode a value: {error}")))
}

/// Reads a text column that has to parse; failing means the Index is corrupt.
fn parsed<T, E>(
    row: &rusqlite::Row<'_>,
    index: usize,
    parse: impl FnOnce(&str) -> Result<T, E>,
) -> rusqlite::Result<T>
where
    E: std::error::Error + Send + Sync + 'static,
{
    let text: String = row.get(index)?;
    parse(&text).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(error))
    })
}

fn from_json<T: serde::de::DeserializeOwned>(
    row: &rusqlite::Row<'_>,
    index: usize,
) -> rusqlite::Result<T> {
    parsed(row, index, |text| serde_json::from_str(text))
}

fn doc_id(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<DocId> {
    parsed(row, index, |text| Ulid::from_string(text).map(DocId))
}

fn quoted(word: &str) -> String {
    format!("\"{}\"", word.replace('"', "\"\""))
}

/// Turns what a user typed into FTS5 terms. Each is quoted, so that nothing in it is read as
/// query syntax; one with inner punctuation, such as a path, becomes a phrase. An identifier
/// is also found where its words are written apart.
fn terms(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_whitespace() || c.is_control())
        // A term the tokenizer finds nothing in would make an empty phrase.
        .filter(|term| term.chars().any(|c| c.is_alphanumeric() || c == '_'))
        .map(|term| {
            let is_identifier = term.chars().all(|c| c.is_alphanumeric() || c == '_');
            let words = if is_identifier {
                identifier_words(term)
            } else {
                Vec::new()
            };
            if words.is_empty() {
                return quoted(term);
            }
            let words: Vec<String> = words.into_iter().map(quoted).collect();
            format!("({} OR ({}))", quoted(term), words.join(" AND "))
        })
        .collect()
}

/// Whether a hit has to hold every word, or any of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Words {
    All,
    Any,
}

impl Words {
    fn join(self, terms: &[String]) -> String {
        match self {
            Self::All => terms.join(" AND "),
            Self::Any => {
                // Words of the question itself would bring in everything.
                let telling: Vec<&str> = terms
                    .iter()
                    .map(String::as_str)
                    .filter(|term| {
                        !FILLER.contains(&term.trim_matches('"').to_lowercase().as_str())
                    })
                    .collect();
                if telling.is_empty() {
                    terms.join(" OR ")
                } else {
                    telling.join(" OR ")
                }
            }
        }
    }
}

const ANY: &str = ":any";

/// Words that say nothing about what is looked for.
const FILLER: [&str; 48] = [
    "a", "about", "an", "and", "any", "are", "as", "at", "be", "been", "by", "can", "did", "do",
    "does", "for", "from", "has", "have", "how", "i", "in", "is", "it", "of", "on", "or", "our",
    "should", "so", "that", "the", "there", "this", "to", "us", "was", "we", "were", "what",
    "when", "where", "which", "who", "why", "will", "with", "you",
];

fn page_cursor(as_of: u64, offset: usize, words: Words) -> String {
    let any = if words == Words::Any { ANY } else { "" };
    format!("{as_of}:{offset}{any}")
}

fn page_offset(cursor: &str, as_of: u64) -> Result<(usize, Words), IndexError> {
    let (place, words) = match cursor.strip_suffix(ANY) {
        Some(place) => (place, Words::Any),
        None => (cursor, Words::All),
    };
    let (made_at, offset) = place
        .split_once(':')
        .and_then(|(made_at, offset)| {
            Some((made_at.parse::<u64>().ok()?, offset.parse::<usize>().ok()?))
        })
        .ok_or_else(|| IndexError::InvalidQuery(format!("{cursor:?} is not a search cursor")))?;
    if made_at == as_of {
        Ok((offset, words))
    } else {
        Err(IndexError::InvalidQuery(format!(
            "the cursor is from when the Index was as of entry {made_at}, and it is now as of \
             {as_of}. Search again without a cursor"
        )))
    }
}

const COLUMNS: &str = "d.doc, d.kind, d.slug, d.title, d.adr_status, d.superseded, d.removed,
    h.rev, h.branch, h.at, h.tags, h.pins";

const FILTERS: &str = "
    (:kinds = '[]' OR d.kind IN (SELECT value FROM json_each(:kinds)))
    AND (:statuses = '[]' OR d.adr_status IN (SELECT value FROM json_each(:statuses)))
    AND NOT EXISTS (
        SELECT 1 FROM json_each(:tags) AS wanted
        WHERE wanted.value NOT IN (SELECT value FROM json_each(h.tags))
    )
    AND (:branch IS NULL OR (d.kind = 'journal' AND h.branch = :branch))
    AND (:since IS NULL OR h.at >= :since)
    AND (:until IS NULL OR h.at <= :until)
    AND (:path IS NULL OR EXISTS (SELECT 1 FROM refs r WHERE r.path = :path AND r.hit = h.id))
    AND (:only IS NULL OR d.doc IN (SELECT value FROM json_each(:only)))
    AND (:include_superseded OR NOT d.superseded)
    AND (:include_removed OR NOT d.removed)";

fn search(connection: &mut Connection, query: &SearchQuery) -> Result<SearchPage, Failure> {
    if query.limit == 0 {
        return Err(IndexError::InvalidQuery("the limit must be at least 1".to_owned()).into());
    }
    let text = query.text.as_deref().filter(|text| !text.trim().is_empty());
    let terms = text.map(terms).unwrap_or_default();

    // One read transaction, so that the hits are the ones "as of" the cursor.
    let transaction = connection.transaction()?;
    let as_of = read_cursor(&transaction)?;
    let (offset, words) = match &query.cursor {
        Some(cursor) => page_offset(cursor, as_of)?,
        None => (0, Words::All),
    };
    let mut page = SearchPage {
        hits: Vec::new(),
        next_cursor: None,
        as_of: seq_of(as_of),
        may_be_behind: false,
        partial: false,
    };
    // Text without a single word in it matches nothing, rather than listing everything.
    if text.is_some() && terms.is_empty() {
        return Ok(page);
    }

    let expression = (!terms.is_empty()).then(|| words.join(&terms));
    let mut used = words;
    page.hits = hits(&transaction, query, expression.as_deref(), offset)?;
    // A question in plain words seldom has all of them in one place.
    if page.hits.is_empty() && query.cursor.is_none() && terms.len() > 1 {
        used = Words::Any;
        page.hits = hits(&transaction, query, Some(&used.join(&terms)), offset)?;
    }
    page.partial = used == Words::Any && !page.hits.is_empty();
    if page.hits.len() > query.limit {
        page.hits.truncate(query.limit);
        let next = offset.saturating_add(query.limit);
        page.next_cursor = Some(page_cursor(as_of, next, used));
    }
    Ok(page)
}

/// The hits from `offset` on, one more than the limit if there are as many.
fn hits(
    transaction: &Transaction<'_>,
    query: &SearchQuery,
    expression: Option<&str>,
    offset: usize,
) -> Result<Vec<SearchHit>, Failure> {
    let kinds: Vec<&str> = query.kinds.iter().map(|kind| kind.as_str()).collect();
    let statuses: Vec<&str> = query.adr_statuses.iter().map(|s| s.as_str()).collect();
    let kinds = json(&kinds)?;
    let statuses = json(&statuses)?;
    let tags = json(&query.tags)?;
    let since = query.since.map(time_key);
    let until = query.until.map(time_key);
    let only = match &query.only_docs {
        Some(docs) => Some(json(docs)?),
        None => None,
    };
    // One more than asked for shows whether there is a next page.
    let limit = i64::try_from(query.limit.saturating_add(1)).unwrap_or(i64::MAX);
    let skip = i64::try_from(offset).unwrap_or(i64::MAX);
    let mut values: Vec<(&str, &dyn ToSql)> = vec![
        (":kinds", &kinds),
        (":statuses", &statuses),
        (":tags", &tags),
        (":branch", &query.branch),
        (":since", &since),
        (":until", &until),
        (":path", &query.references_path),
        (":only", &only),
        (":include_superseded", &query.include_superseded),
        (":include_removed", &query.include_removed),
        (":limit", &limit),
        (":offset", &skip),
    ];
    // Ties are broken by what a rebuild preserves, which rowids are not.
    let sql = match &expression {
        Some(expression) => {
            values.push((":match", expression));
            format!(
                "SELECT {COLUMNS}, snippet(search, 2, '', '', '…', 32)
                 FROM search
                 JOIN hits h ON h.id = search.rowid
                 JOIN docs d ON d.doc = h.doc
                 WHERE search MATCH :match AND {FILTERS}
                 ORDER BY bm25(search, 5.0, 3.0, 1.0, 1.0), h.at DESC, d.doc, h.rev DESC
                 LIMIT :limit OFFSET :offset"
            )
        }
        None => format!(
            "SELECT {COLUMNS}, substr(search.body, 1, {chars})
             FROM hits h
             JOIN docs d ON d.doc = h.doc
             JOIN search ON search.rowid = h.id
             WHERE {FILTERS}
             ORDER BY h.at DESC, d.doc, h.rev DESC
             LIMIT :limit OFFSET :offset",
            // Room for the whitespace that is collapsed away.
            chars = SNIPPET_CHARS * 2
        ),
    };
    let mut hits: Vec<SearchHit> = transaction
        .prepare_cached(&sql)?
        .query_map(values.as_slice(), search_hit)?
        .collect::<rusqlite::Result<_>>()?;
    if expression.is_none() {
        for hit in &mut hits {
            hit.snippet = opening(&hit.snippet);
        }
    }
    Ok(hits)
}

/// A row of [`COLUMNS`] followed by the snippet.
fn search_hit(row: &rusqlite::Row<'_>) -> rusqlite::Result<SearchHit> {
    let kind: Kind = parsed(row, 1, str::parse)?;
    let rev = parsed(row, 7, |text| Ulid::from_string(text).map(RevId))?;
    let adr_status = match row.get::<_, Option<String>>(4)? {
        Some(_) => Some(parsed(row, 4, str::parse)?),
        None => None,
    };
    Ok(SearchHit {
        doc: doc_id(row, 0)?,
        kind,
        slug: parsed(row, 2, str::parse)?,
        title: row.get(3)?,
        adr_status,
        superseded: row.get(5)?,
        removed: row.get(6)?,
        journal_entry: (kind == Kind::Journal).then_some(rev),
        branch: row.get(8)?,
        at: parsed(row, 9, str::parse)?,
        tags: from_json(row, 10)?,
        pins: from_json(row, 11)?,
        snippet: row.get(12)?,
    })
}

/// The start of a body, on one line.
fn opening(body: &str) -> String {
    let line = body.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(SNIPPET_CHARS) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

fn referencing(connection: &Connection, path: &str) -> rusqlite::Result<Vec<DocId>> {
    connection
        .prepare_cached(
            "SELECT d.doc FROM refs r
             JOIN hits h ON h.id = r.hit
             JOIN docs d ON d.doc = h.doc AND d.rev = h.rev
             WHERE r.path = ?1 AND NOT d.removed
             ORDER BY d.doc",
        )?
        .query_map([path], |row| doc_id(row, 0))?
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn the_default_path_is_under_the_cache_directory() {
        let store = StoreId(Uuid::nil());
        let project = ProjectId::new("github.com/owner/repo").unwrap();
        let tail = format!("annals/index/{store}/github.com%2Fowner%2Frepo.db");
        let path = |cache: Option<&str>| {
            path_in(
                cache.map(OsString::from),
                Some(PathBuf::from("/home/someone")),
                store,
                &project,
            )
            .unwrap()
        };
        assert_eq!(path(Some("/cache")), Path::new("/cache").join(&tail));
        for ignored in [None, Some(""), Some("relative")] {
            assert_eq!(
                path(ignored),
                Path::new("/home/someone/.cache").join(&tail),
                "{ignored:?}"
            );
        }
        assert!(matches!(
            path_in(None, None, store, &project),
            Err(IndexError::Open { .. })
        ));
    }

    #[test]
    fn user_text_becomes_quoted_words() {
        let expression = |text| Words::All.join(&terms(text));
        assert_eq!(
            expression("  verify src/auth.rs "),
            r#""verify" AND "src/auth.rs""#
        );
        assert_eq!(
            expression(r#"say "hi" - NOT title:x* \0"#),
            r#""say" AND """hi""" AND "NOT" AND "title:x*" AND "\0""#
        );
        assert_eq!(
            expression("the userId"),
            r#""the" AND ("userId" OR ("user" AND "Id"))"#
        );
        assert_eq!(terms("-> :: \""), [""; 0]);
        assert_eq!(
            Words::Any.join(&terms("Why did we choose Effect")),
            r#""choose" OR "Effect""#
        );
        assert_eq!(Words::Any.join(&terms("to be")), r#""to" OR "be""#);
    }

    #[test]
    fn entries_fetched_before_a_rebuild_are_not_applied_over_the_gap() {
        let temp = tempfile::tempdir().unwrap();
        let mut connection = connect(&temp.path().join("index.db")).unwrap();
        let fetched = Batch {
            entries: vec![Seq(5), Seq(6)],
            docs: Vec::new(),
        };
        let applied = apply(&mut connection, &fetched).unwrap();
        assert_eq!((applied.cursor, applied.entries), (0, 0));
        assert_eq!(read_cursor(&connection).unwrap(), 0);
    }
}
