//! Moving a Project between Stores (spec §13).

mod common;

use std::collections::HashSet;
use std::num::NonZeroU64;
use std::path::Path as FsPath;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use common::detached;
use mcp_docs_core::change::Change;
use mcp_docs_core::document::{DocRef, Kind, Slug};
use mcp_docs_core::project::{
    Committed, HaltCause, MoveError, NewDocument, NewEntry, Project, ProjectError, Revise,
};
use mcp_docs_core::store::{
    AppendOutcome, Capabilities, CurrentViewChange, DocId, Entry, ObjectBackend, ProjectId,
    RemovedContent, Result, RevId, Seq, Store, StoreError, StoreId, SweepReport,
};
use tempfile::TempDir;

const SECRET: &str = "THISISAVERYLONGANDVERYOBVIOUSTESTVALUE";

fn id() -> ProjectId {
    ProjectId::new("demo").unwrap()
}

struct Folder {
    temp: TempDir,
    store: Arc<dyn Store>,
}

impl Folder {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let store = Arc::new(
            ObjectBackend::open_folder(temp.path().to_path_buf())
                .await
                .unwrap(),
        );
        Self { temp, store }
    }

    async fn open(&self) -> Project {
        open(self.store.clone()).await
    }

    fn files(&self, under: &str) -> Vec<String> {
        let root = self.temp.path().join("projects/demo").join(under);
        let mut found = Vec::new();
        let mut pending = vec![root.clone()];
        while let Some(dir) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for entry in entries {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    let inside = path.strip_prefix(&root).unwrap();
                    found.push(inside.display().to_string());
                }
            }
        }
        found.sort();
        found
    }

    /// Whether any file of the Store holds `needle`.
    fn holds(&self, needle: &str) -> bool {
        fn search(dir: &FsPath, needle: &[u8]) -> bool {
            std::fs::read_dir(dir).unwrap().any(|entry| {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    search(&path, needle)
                } else {
                    std::fs::read(path)
                        .unwrap()
                        .windows(needle.len())
                        .any(|window| window == needle)
                }
            })
        }
        search(self.temp.path(), needle.as_bytes())
    }
}

async fn open(store: Arc<dyn Store>) -> Project {
    Project::open(store, id())
        .await
        .unwrap()
        .with_checkpoint_interval(NonZeroU64::new(2).unwrap())
}

fn named(text: &str) -> DocRef {
    text.parse().unwrap()
}

async fn create(project: &Project, kind: Kind, name: &str, body: &str) -> (DocId, RevId) {
    let committed = project
        .create(
            &detached(),
            NewDocument {
                kind,
                slug: Slug::new(name).unwrap(),
                title: name.to_owned(),
                tags: Vec::new(),
                body: body.to_owned(),
                adr_status: None,
                supersedes: None,
            },
        )
        .await
        .unwrap();
    ids(&committed)
}

fn ids(committed: &Committed) -> (DocId, RevId) {
    (
        committed.entry.change.doc().unwrap(),
        committed.entry.change.revision().unwrap(),
    )
}

async fn revise(
    project: &Project,
    doc: DocId,
    base: RevId,
    body: &str,
    slug: Option<&str>,
) -> RevId {
    let committed = project
        .revise(
            &detached(),
            &DocRef::Id(doc),
            Revise {
                base,
                body: body.to_owned(),
                slug: slug.map(|slug| Slug::new(slug).unwrap()),
                title: None,
                tags: None,
            },
        )
        .await
        .unwrap();
    ids(&committed).1
}

async fn note(project: &Project, body: &str) -> (DocId, RevId) {
    let committed = project
        .append_journal(
            &detached(),
            NewEntry {
                journal: Some(named("journal/main")),
                body: body.to_owned(),
                ..NewEntry::default()
            },
        )
        .await
        .unwrap();
    ids(&committed)
}

async fn log(store: &dyn Store) -> Vec<Entry> {
    store.entries_since(&id(), None, 1000).await.unwrap()
}

/// A Doc with two Revisions and a rename, an ADR, and a Journal with an erased Entry.
async fn populate(project: &Project) -> RevId {
    let (doc, rev) = create(project, Kind::Doc, "first", "one").await;
    revise(project, doc, rev, "two", Some("renamed")).await;
    create(project, Kind::Adr, "choice", "because").await;
    let (journal, secret) = note(project, SECRET).await;
    note(project, "after").await;
    project
        .erase(&detached(), &DocRef::Id(journal), secret, None)
        .await
        .unwrap();
    secret
}

/// Checks that the target holds exactly the log up to the handover, and every Revision of it
/// that was not erased.
async fn assert_moved(source: &Folder, target: &Folder) {
    let ours = log(source.store.as_ref()).await;
    let (moved, copied) = ours.split_last().unwrap();
    assert_eq!(
        moved.change,
        Change::Moved {
            to: target.store.id()
        }
    );
    let theirs = log(target.store.as_ref()).await;
    assert_eq!(&theirs[..copied.len()], copied);
    let new = target.open().await;
    let old = source.open().await;
    let state = new.state().await;
    let before = old.state().await;
    for document in before.documents() {
        for record in &document.revisions {
            let found = target
                .store
                .revision(&id(), document.id, record.rev)
                .await
                .unwrap();
            assert_eq!(
                found.is_some(),
                state
                    .document(document.id)
                    .unwrap()
                    .erased(record.rev)
                    .is_none()
            );
        }
    }
}

#[tokio::test]
async fn a_move_keeps_the_numbers_and_hands_over() {
    let (source, target) = (Folder::new().await, Folder::new().await);
    let old = source.open().await;
    populate(&old).await;
    let head = old.sync().await.unwrap().unwrap();
    let before = old.state().await;

    let new = target.open().await;
    let handover = old.move_to(&detached(), &new).await.unwrap();
    assert_eq!(handover.entries, head.0);
    assert_eq!(handover.seq, Seq(head.0 + 1));
    assert!(!handover.resumed);
    assert_eq!(handover.revisions, 4);
    assert!(handover.checkpoints > 0);
    assert_moved(&source, &target).await;
    assert_eq!(new.sync().await.unwrap(), Some(head));
    assert_eq!(new.state().await, before);
    assert_eq!(
        target.store.checkpoints(&id()).await.unwrap(),
        source.store.checkpoints(&id()).await.unwrap()
    );
    // The Current View is fresh, without the erased Entry or the old Slug.
    assert_eq!(target.files("current"), source.files("current"));
    assert!(
        target
            .files("current")
            .contains(&"doc/renamed.md".to_owned())
    );
    assert!(!target.holds(SECRET));

    // The new Store takes the next number.
    let (_, _) = create(&new, Kind::Doc, "next", "x").await;
    assert_eq!(new.sync().await.unwrap(), Some(Seq(head.0 + 1)));
}

#[tokio::test]
async fn the_old_store_is_read_and_not_written_after_a_move() {
    let (source, target) = (Folder::new().await, Folder::new().await);
    let old = source.open().await;
    populate(&old).await;
    let stale = source.open().await;
    old.move_to(&detached(), &target.open().await)
        .await
        .unwrap();
    let to = target.store.id();

    for handle in [stale, source.open().await] {
        let halt = handle.sync_readable().await.unwrap().unwrap();
        assert_eq!(halt.cause, HaltCause::Moved { to });
        let read = handle
            .read(&named("doc/renamed"), None, None)
            .await
            .unwrap();
        assert_eq!(read.body, "two");
        let refused = handle
            .create(
                &detached(),
                NewDocument {
                    kind: Kind::Doc,
                    slug: Slug::new("late").unwrap(),
                    title: "late".to_owned(),
                    tags: Vec::new(),
                    body: String::new(),
                    adr_status: None,
                    supersedes: None,
                },
            )
            .await
            .unwrap_err();
        let message = refused.to_string();
        assert!(matches!(refused, ProjectError::Moved { .. }), "{message}");
        assert!(
            message.contains(&format!("Project moved to Store {to}; update your config")),
            "{message}"
        );
    }
    assert_eq!(
        log(source.store.as_ref()).await.len(),
        log(target.store.as_ref()).await.len() + 1
    );
}

#[tokio::test]
async fn a_target_that_has_the_project_is_refused_untouched() {
    let (source, target) = (Folder::new().await, Folder::new().await);
    let old = source.open().await;
    populate(&old).await;
    let new = target.open().await;
    create(&new, Kind::Doc, "theirs", "x").await;
    let before = log(target.store.as_ref()).await;
    let revisions = target.files("revisions");

    let error = old.move_to(&detached(), &new).await.unwrap_err();
    assert!(
        matches!(
            error,
            ProjectError::Move(MoveError::TargetHasProject { seq: Seq(1), .. })
        ),
        "{error}"
    );
    assert_eq!(log(target.store.as_ref()).await, before);
    assert_eq!(target.files("revisions"), revisions);
    assert!(old.sync_readable().await.unwrap().is_none());

    let same = old.move_to(&detached(), &source.open().await).await;
    assert!(matches!(
        same,
        Err(ProjectError::Move(MoveError::SameStore(_)))
    ));
}

/// What a rigged Store does when the move reaches a given point.
enum Trick {
    /// Another writer commits just before the handover takes its number.
    WriteBeforeHandover(Arc<Project>),
    /// Another writer erases just before the handover takes its number.
    EraseBeforeHandover(Arc<Project>, DocId, RevId),
    /// The Store fails after this many appends.
    FailAfter(usize),
    /// The handover is committed, but the answer is lost.
    LoseHandover,
}

struct Rigged {
    inner: Arc<dyn Store>,
    trick: Trick,
    fired: AtomicUsize,
}

impl std::fmt::Debug for Rigged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.inner.fmt(f)
    }
}

impl Rigged {
    fn new(inner: &Arc<dyn Store>, trick: Trick) -> Arc<Self> {
        Arc::new(Self {
            inner: inner.clone(),
            trick,
            fired: AtomicUsize::new(0),
        })
    }
}

fn unreachable_store() -> StoreError {
    StoreError::NotFound("the bucket".to_owned())
}

#[async_trait]
impl Store for Rigged {
    fn id(&self) -> StoreId {
        self.inner.id()
    }

    fn layout_version(&self) -> u32 {
        self.inner.layout_version()
    }

    fn read_only(&self) -> bool {
        self.inner.read_only()
    }

    async fn probe(&self) -> Result<Capabilities> {
        self.inner.probe().await
    }

    async fn append(
        &self,
        project: &ProjectId,
        entry: &Entry,
        revisions: &[(DocId, RevId, Bytes)],
    ) -> Result<AppendOutcome> {
        let handover = matches!(entry.change, Change::Moved { .. });
        match &self.trick {
            Trick::WriteBeforeHandover(writer)
                if handover && self.fired.fetch_add(1, Ordering::SeqCst) == 0 =>
            {
                note(writer, "squeezed in").await;
            }
            Trick::EraseBeforeHandover(writer, doc, rev)
                if handover && self.fired.fetch_add(1, Ordering::SeqCst) == 0 =>
            {
                writer
                    .erase(&detached(), &DocRef::Id(*doc), *rev, None)
                    .await
                    .unwrap();
            }
            Trick::FailAfter(appends) if self.fired.fetch_add(1, Ordering::SeqCst) >= *appends => {
                return Err(unreachable_store());
            }
            Trick::LoseHandover if handover => {
                self.inner.append(project, entry, revisions).await?;
                return Err(unreachable_store());
            }
            _ => {}
        }
        self.inner.append(project, entry, revisions).await
    }

    async fn entry(&self, project: &ProjectId, seq: Seq) -> Result<Option<Entry>> {
        self.inner.entry(project, seq).await
    }

    async fn revision(&self, project: &ProjectId, doc: DocId, rev: RevId) -> Result<Option<Bytes>> {
        self.inner.revision(project, doc, rev).await
    }

    async fn checkpoints(&self, project: &ProjectId) -> Result<Vec<Seq>> {
        self.inner.checkpoints(project).await
    }

    async fn checkpoint(&self, project: &ProjectId, seq: Seq) -> Result<Option<Bytes>> {
        self.inner.checkpoint(project, seq).await
    }

    async fn put_checkpoint(&self, project: &ProjectId, seq: Seq, bytes: Bytes) -> Result<()> {
        self.inner.put_checkpoint(project, seq, bytes).await
    }

    async fn write_current_view(
        &self,
        project: &ProjectId,
        changes: &[CurrentViewChange],
    ) -> Result<()> {
        self.inner.write_current_view(project, changes).await
    }

    async fn erase_revision(&self, project: &ProjectId, doc: DocId, rev: RevId) -> Result<()> {
        self.inner.erase_revision(project, doc, rev).await
    }

    async fn remove_content(&self, project: &ProjectId) -> Result<RemovedContent> {
        self.inner.remove_content(project).await
    }

    async fn projects(&self) -> Result<Vec<ProjectId>> {
        self.inner.projects().await
    }

    async fn sweep(
        &self,
        project: &ProjectId,
        keep: &HashSet<(DocId, RevId)>,
        grace: Duration,
        dry_run: bool,
    ) -> Result<SweepReport> {
        self.inner.sweep(project, keep, grace, dry_run).await
    }
}

#[tokio::test]
async fn a_write_that_beats_the_handover_is_moved_too() {
    let (source, target) = (Folder::new().await, Folder::new().await);
    populate(&source.open().await).await;
    let writer = Arc::new(source.open().await);
    let rigged = Rigged::new(&source.store, Trick::WriteBeforeHandover(writer.clone()));
    let old = open(rigged.clone()).await;
    let head = old.sync().await.unwrap().unwrap();
    let new = target.open().await;

    let handover = old.move_to(&detached(), &new).await.unwrap();
    assert_eq!(handover.entries, head.0 + 1);
    assert_eq!(rigged.fired.load(Ordering::SeqCst), 2);
    assert_moved(&source, &target).await;
    let journal = new.read(&named("journal/main"), None, None).await.unwrap();
    assert_eq!(journal.body, "squeezed in");
    // Whoever comes after the handover loses.
    assert!(matches!(
        writer.sync().await,
        Err(ProjectError::Moved { .. })
    ));
}

#[tokio::test]
async fn an_erasure_during_a_move_reaches_the_copy() {
    let (source, target) = (Folder::new().await, Folder::new().await);
    let setup = source.open().await;
    let (journal, secret) = note(&setup, SECRET).await;
    note(&setup, "after").await;
    let writer = Arc::new(source.open().await);
    let rigged = Rigged::new(
        &source.store,
        Trick::EraseBeforeHandover(writer, journal, secret),
    );
    let new = target.open().await;

    let handover = open(rigged).await.move_to(&detached(), &new).await.unwrap();
    assert_eq!(handover.revisions, 1);
    assert_moved(&source, &target).await;
    assert!(!target.holds(SECRET));
}

#[tokio::test]
async fn an_erased_revision_left_in_the_source_is_not_copied() {
    let (source, target) = (Folder::new().await, Folder::new().await);
    let old = source.open().await;
    let secret = populate(&old).await;
    let journal = old
        .read(&named("journal/main"), None, None)
        .await
        .unwrap()
        .document
        .id;
    // As if deleting the object had failed after the erasure was committed.
    let object = source
        .temp
        .path()
        .join(format!("projects/demo/revisions/{journal}/{secret}.md"));
    std::fs::write(&object, SECRET).unwrap();

    old.move_to(&detached(), &target.open().await)
        .await
        .unwrap();
    assert!(!target.holds(SECRET));
    old.remove_moved_content().await.unwrap();
    assert!(!source.holds(SECRET));
}

#[tokio::test]
async fn an_interrupted_move_carries_on() {
    for appends in 0..4 {
        let (source, target) = (Folder::new().await, Folder::new().await);
        let old = source.open().await;
        populate(&old).await;
        let rigged = Rigged::new(&target.store, Trick::FailAfter(appends));
        old.move_to(&detached(), &open(rigged).await)
            .await
            .unwrap_err();
        // Nothing was handed over, and the source goes on as before.
        note(&old, "meanwhile").await;
        let (doc, rev) = create(&old, Kind::Doc, "later", "x").await;
        revise(&old, doc, rev, "y", None).await;

        let handover = old
            .move_to(&detached(), &target.open().await)
            .await
            .unwrap();
        assert!(!handover.resumed);
        assert_moved(&source, &target).await;
        assert_eq!(target.files("current"), source.files("current"));
    }
}

#[tokio::test]
async fn a_move_interrupted_after_the_handover_is_verified_not_repeated() {
    let (source, target) = (Folder::new().await, Folder::new().await);
    populate(&source.open().await).await;
    let rigged = Rigged::new(&source.store, Trick::LoseHandover);
    let new = target.open().await;
    open(rigged)
        .await
        .move_to(&detached(), &new)
        .await
        .unwrap_err();

    // The target has gone on since, erasing something the source still holds.
    new.sync().await.unwrap();
    let state = new.state().await;
    let adr = state
        .by_slug(Kind::Adr, &Slug::new("choice").unwrap())
        .unwrap();
    let (doc, rev) = (adr.id, adr.current);
    let revised = revise(&new, doc, rev, "better", None).await;
    new.erase(&detached(), &DocRef::Id(doc), rev, None)
        .await
        .unwrap();
    let log_before = log(target.store.as_ref()).await;

    let handover = source
        .open()
        .await
        .move_to(&detached(), &target.open().await)
        .await
        .unwrap();
    assert!(handover.resumed);
    assert_eq!(log(target.store.as_ref()).await, log_before);
    assert!(
        target
            .store
            .revision(&id(), doc, rev)
            .await
            .unwrap()
            .is_none(),
        "erased in the new Store, so it stays erased"
    );
    assert!(
        target
            .store
            .revision(&id(), doc, revised)
            .await
            .unwrap()
            .is_some()
    );

    // Moving on to somewhere else from the old Store is refused with where it went.
    let elsewhere = Folder::new().await;
    let refused = source
        .open()
        .await
        .move_to(&detached(), &elsewhere.open().await)
        .await;
    assert!(matches!(refused, Err(ProjectError::Moved { .. })));
}

#[tokio::test]
async fn removing_the_source_keeps_its_change_log() {
    let (source, target) = (Folder::new().await, Folder::new().await);
    let old = source.open().await;
    populate(&old).await;
    assert!(matches!(
        old.remove_moved_content().await,
        Err(ProjectError::Move(MoveError::NotMoved))
    ));
    // A Project whose id nests under this one is left alone.
    let nested = Project::open(
        source.store.clone(),
        ProjectId::new("demo/current").unwrap(),
    )
    .await
    .unwrap();
    create(&nested, Kind::Doc, "nested", "kept").await;
    let stale = source.open().await;

    let new = target.open().await;
    old.move_to(&detached(), &new).await.unwrap();
    let log_after = log(source.store.as_ref()).await;
    let removed = old.remove_moved_content().await.unwrap();
    assert_eq!(removed.revisions, 4);
    assert!(removed.checkpoints > 0);
    assert!(removed.views > 0);
    assert_eq!(source.files("revisions"), Vec::<String>::new());
    assert_eq!(source.files("checkpoints"), Vec::<String>::new());
    assert_eq!(log(source.store.as_ref()).await, log_after);
    assert_eq!(
        nested
            .read(&named("doc/nested"), None, None)
            .await
            .unwrap()
            .body,
        "kept"
    );
    for kind in ["doc", "adr", "journal"] {
        assert_eq!(
            source.files(&format!("current/{kind}")),
            Vec::<String>::new()
        );
    }

    // Rerunning is harmless, and stale clients are told where the Project went.
    let handover = old.move_to(&detached(), &new).await.unwrap();
    assert!(handover.resumed);
    assert_eq!(
        old.remove_moved_content().await.unwrap(),
        RemovedContent::default()
    );
    let fresh = source.open().await;
    for handle in [stale, fresh] {
        let error = handle
            .read(&named("doc/renamed"), None, None)
            .await
            .unwrap_err();
        assert!(matches!(error, ProjectError::Moved { .. }), "{error}");
        assert_eq!(handle.history(&named("adr/choice")).await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn an_empty_project_has_nothing_to_move() {
    let (source, target) = (Folder::new().await, Folder::new().await);
    let moved = source
        .open()
        .await
        .move_to(&detached(), &target.open().await)
        .await;
    assert!(matches!(moved, Err(ProjectError::Move(MoveError::Empty))));
}
