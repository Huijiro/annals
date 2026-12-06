//! The Project handle against real Stores.

mod common;

use std::collections::HashSet;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use common::{GitRepo, detached};
use mcp_docs_core::change::Change;
use mcp_docs_core::document::{AdrStatus, DocRef, Kind, Slug};
use mcp_docs_core::project::{
    Committed, Frontmatter, NewDocument, NewEntry, Project, ProjectError, Revise, Warning,
};
use mcp_docs_core::reference::Staleness;
use mcp_docs_core::state::{ProjectState, Rejection};
use mcp_docs_core::store::{
    AppendOutcome, Capabilities, CurrentViewChange, CurrentViewSupport, DocId, Entry,
    ObjectBackend, ProjectId, RemovedContent, Result, RevId, Seq, Store, StoreError, StoreId,
    SweepReport, open_store,
};
use object_store::ObjectStoreExt;
use object_store::memory::InMemory;
use object_store::path::Path;
use tempfile::TempDir;
use tokio::sync::Barrier;

struct Fixture {
    // Held so the directory outlives the test.
    _temp: Option<TempDir>,
    store: Arc<dyn Store>,
}

impl Fixture {
    async fn memory() -> Self {
        Self {
            _temp: None,
            store: open_store("memory://", None).await.unwrap(),
        }
    }

    async fn folder() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let store = Arc::new(
            ObjectBackend::open_folder(temp.path().to_path_buf())
                .await
                .unwrap(),
        );
        Self {
            _temp: Some(temp),
            store,
        }
    }

    async fn open(&self) -> Project {
        Project::open(self.store.clone(), id()).await.unwrap()
    }

    /// The files in a Current View directory, as (name, text), sorted by name.
    fn views(&self, path: &str) -> Vec<(String, String)> {
        let root = self._temp.as_ref().expect("a folder Store").path();
        let entries = match std::fs::read_dir(root.join("projects/demo/current").join(path)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(error) => panic!("{error}"),
        };
        let mut views: Vec<(String, String)> = entries
            .map(|entry| {
                let entry = entry.unwrap();
                let text = std::fs::read_to_string(entry.path()).unwrap();
                (entry.file_name().into_string().unwrap(), text)
            })
            .collect();
        views.sort();
        views
    }

    async fn view(&self, path: &str) -> Option<String> {
        let root = self._temp.as_ref().expect("a folder Store").path();
        match std::fs::read_to_string(root.join("projects/demo/current").join(path)) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => panic!("{error}"),
        }
    }
}

/// A Store that misbehaves on request.
#[derive(Debug)]
struct Rigged {
    inner: Arc<dyn Store>,
    /// Holds the first two appends until both have arrived, so that they race for one number.
    start_line: Option<(Barrier, AtomicUsize)>,
    lost: AtomicUsize,
    always_taken: bool,
    current_view: CurrentViewSupport,
    failing_checkpoints: bool,
    failing_erasure: AtomicBool,
}

impl Rigged {
    fn new(inner: Arc<dyn Store>) -> Self {
        Self {
            inner,
            start_line: None,
            lost: AtomicUsize::new(0),
            always_taken: false,
            current_view: CurrentViewSupport::ClientWrites,
            failing_checkpoints: false,
            failing_erasure: AtomicBool::new(false),
        }
    }

    fn racing(inner: Arc<dyn Store>) -> Arc<Self> {
        Arc::new(Self {
            start_line: Some((Barrier::new(2), AtomicUsize::new(0))),
            ..Self::new(inner)
        })
    }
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
        let mut capabilities = self.inner.probe().await?;
        capabilities.current_view = self.current_view;
        Ok(capabilities)
    }

    async fn append(
        &self,
        project: &ProjectId,
        entry: &Entry,
        revisions: &[(DocId, RevId, Bytes)],
    ) -> Result<AppendOutcome> {
        if self.always_taken {
            return Ok(AppendOutcome::SeqTaken);
        }
        if let Some((barrier, arrived)) = &self.start_line
            && arrived.fetch_add(1, Ordering::SeqCst) < 2
        {
            barrier.wait().await;
        }
        let outcome = self.inner.append(project, entry, revisions).await?;
        if outcome == AppendOutcome::SeqTaken {
            self.lost.fetch_add(1, Ordering::SeqCst);
        }
        Ok(outcome)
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
        if self.failing_checkpoints {
            return Err(StoreError::NotFound("the bucket".to_owned()));
        }
        self.inner.put_checkpoint(project, seq, bytes).await
    }

    async fn write_current_view(
        &self,
        project: &ProjectId,
        changes: &[CurrentViewChange],
    ) -> Result<()> {
        assert_eq!(self.current_view, CurrentViewSupport::ClientWrites);
        self.inner.write_current_view(project, changes).await
    }

    async fn erase_revision(&self, project: &ProjectId, doc: DocId, rev: RevId) -> Result<()> {
        if self.failing_erasure.load(Ordering::SeqCst) {
            return Err(StoreError::NotFound("the bucket".to_owned()));
        }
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
        referenced: &HashSet<(DocId, RevId)>,
        grace: Duration,
        dry_run: bool,
    ) -> Result<SweepReport> {
        self.inner.sweep(project, referenced, grace, dry_run).await
    }
}

fn id() -> ProjectId {
    ProjectId::new("demo").unwrap()
}

fn slug(text: &str) -> Slug {
    Slug::new(text).unwrap()
}

fn named(text: &str) -> DocRef {
    text.parse().unwrap()
}

fn new(kind: Kind, name: &str, body: &str) -> NewDocument {
    NewDocument {
        kind,
        slug: slug(name),
        title: name.to_owned(),
        tags: Vec::new(),
        body: body.to_owned(),
        adr_status: None,
        supersedes: None,
    }
}

fn edit(base: RevId, body: &str) -> Revise {
    Revise {
        base,
        body: body.to_owned(),
        slug: None,
        title: None,
        tags: None,
    }
}

fn note(journal: Option<&str>, body: &str) -> NewEntry {
    NewEntry {
        journal: journal.map(named),
        body: body.to_owned(),
        ..NewEntry::default()
    }
}

fn ids(committed: &Committed) -> (DocId, RevId) {
    assert!(committed.warnings.is_empty(), "{:?}", committed.warnings);
    (
        committed.entry.change.doc().unwrap(),
        committed.entry.change.revision().unwrap(),
    )
}

async fn full_replay(store: &dyn Store) -> ProjectState {
    let mut state = ProjectState::default();
    for entry in store.entries_since(&id(), None, usize::MAX).await.unwrap() {
        state.apply(&entry).unwrap();
    }
    state
}

#[tokio::test]
async fn a_revision_carries_its_envelope_and_reads_back_with_staleness() {
    let git = GitRepo::new();
    git.git(&["remote", "add", "origin", "git@example.invalid:Me/Demo.git"]);
    let fixture = Fixture::folder().await;
    let project = fixture.open().await;
    let context = git.context();
    let body = "See [auth](repo:src/auth.rs) and <repo:src/nested>.\n";
    let (doc, first) = ids(&project
        .create(&context, new(Kind::Doc, "auth", body))
        .await
        .unwrap());

    git.write("src/auth.rs", "changed\n");
    let repo = git.repo();
    let read = project
        .read(&named("doc/auth"), None, Some(&repo))
        .await
        .unwrap();
    assert_eq!((read.document.id, read.revision), (doc, first));
    assert_eq!(read.body, body);
    let envelope = &read.envelope;
    assert_eq!(envelope.author, common::author());
    assert_eq!(envelope.repo.as_deref(), Some("example.invalid/me/demo"));
    assert_eq!(envelope.branch.as_deref(), Some("main"));
    assert_eq!(envelope.head, Some(git.git(&["rev-parse", "HEAD"])));
    assert_eq!((envelope.base_revision, envelope.dirty), (None, false));
    assert_eq!(envelope.pins, read.document.pins);
    let states: Vec<_> = read
        .references
        .iter()
        .map(|r| (r.path.as_str(), &r.staleness))
        .collect();
    assert_eq!(
        states,
        [
            ("src/auth.rs", &Staleness::Changed),
            ("src/nested", &Staleness::Fresh)
        ]
    );
    // Reading never changes a Pin.
    assert_eq!(project.state().await.head(), Some(Seq(1)));

    let blind = project.read(&doc.into(), None, None).await.unwrap();
    assert!(
        blind
            .references
            .iter()
            .all(|r| r.staleness == Staleness::Unverifiable)
    );

    let (_, second) = ids(&project.repin(&context, &doc.into(), first).await.unwrap());
    let repinned = project.read(&doc.into(), None, Some(&repo)).await.unwrap();
    assert_eq!(repinned.body, body);
    assert_eq!(repinned.revision, second);
    assert_eq!(repinned.envelope.base_revision, Some(first));
    assert!(repinned.envelope.dirty);
    assert!(
        repinned
            .references
            .iter()
            .all(|r| r.staleness == Staleness::Fresh)
    );
    let old = project
        .read(&doc.into(), Some(first), Some(&repo))
        .await
        .unwrap();
    assert_eq!(old.references[0].staleness, Staleness::Changed);

    let history = project.history(&named("doc/auth")).await.unwrap();
    assert_eq!(
        history.iter().map(|e| e.seq).collect::<Vec<_>>(),
        [Seq(1), Seq(2)]
    );

    assert!(matches!(
        project.repin(&detached(), &doc.into(), second).await,
        Err(ProjectError::Rejected(Rejection::Invalid(_)))
    ));
    assert!(matches!(
        project.repin(&context, &doc.into(), first).await,
        Err(ProjectError::Rejected(Rejection::Conflict { current, .. })) if current == second
    ));
}

#[tokio::test]
async fn a_reference_written_without_a_checkout_is_unverifiable() {
    let git = GitRepo::new();
    let fixture = Fixture::memory().await;
    let project = fixture.open().await;
    let body = "<repo:src/auth.rs>";
    project
        .create(&detached(), new(Kind::Doc, "auth", body))
        .await
        .unwrap();
    let read = project
        .read(&named("doc/auth"), None, Some(&git.repo()))
        .await
        .unwrap();
    assert_eq!(read.references[0].pin, None);
    assert_eq!(read.references[0].staleness, Staleness::Unverifiable);

    assert!(matches!(
        project
            .create(&detached(), new(Kind::Doc, "bad", "[x](repo:../up)"))
            .await,
        Err(ProjectError::Reference(_))
    ));
}

#[tokio::test]
async fn an_adr_changes_status_without_a_new_revision() {
    let fixture = Fixture::folder().await;
    let project = fixture.open().await;
    let writer = detached();
    let (older, _) = ids(&project
        .create(&writer, new(Kind::Adr, "use-mysql", "Why.\n"))
        .await
        .unwrap());
    let mut replacement = new(Kind::Adr, "use-postgres", "Because.\n");
    replacement.supersedes = Some(named("adr/use-mysql"));
    let (newer, rev) = ids(&project.create(&writer, replacement).await.unwrap());

    let accepted = project
        .set_adr_status(&writer, &newer.into(), rev, AdrStatus::Accepted)
        .await
        .unwrap();
    assert_eq!(accepted.entry.envelope.base_revision, Some(rev));

    let read = project.read(&newer.into(), None, None).await.unwrap();
    assert_eq!(read.revision, rev);
    let Frontmatter::Document(frontmatter) = read.frontmatter else {
        panic!("an ADR has Document frontmatter");
    };
    assert_eq!(frontmatter.status, Some(AdrStatus::Accepted));
    assert_eq!(frontmatter.supersedes, Some(older));
    let view = fixture.view("adr/use-postgres.md").await.unwrap();
    assert!(view.contains("status: accepted"), "{view}");
    assert!(view.ends_with("Because.\n"));
    let superseded = project.read(&older.into(), None, None).await.unwrap();
    assert_eq!(superseded.superseded_by, [newer]);

    assert!(matches!(
        project
            .revise(&writer, &newer.into(), edit(rev, "no"))
            .await,
        Err(ProjectError::Rejected(Rejection::Frozen { .. }))
    ));
}

#[tokio::test]
async fn the_current_view_follows_creation_rename_removal_and_restore() {
    let fixture = Fixture::folder().await;
    let project = fixture.open().await;
    let writer = detached();
    let (doc, first) = ids(&project
        .create(&writer, new(Kind::Doc, "old", "one\n"))
        .await
        .unwrap());
    assert!(
        fixture
            .view("doc/old.md")
            .await
            .unwrap()
            .ends_with("---\none\n")
    );

    let mut rename = edit(first, "two\n");
    rename.slug = Some(slug("new"));
    let (_, second) = ids(&project.revise(&writer, &doc.into(), rename).await.unwrap());
    assert_eq!(fixture.view("doc/old.md").await, None);
    assert!(
        fixture
            .view("doc/new.md")
            .await
            .unwrap()
            .ends_with("---\ntwo\n")
    );
    // The old Slug still finds it.
    let read = project.read(&named("doc/old"), None, None).await.unwrap();
    assert_eq!(read.document.slug, slug("new"));

    project
        .remove(&writer, &doc.into(), second, "obsolete")
        .await
        .unwrap();
    assert_eq!(fixture.view("doc/new.md").await, None);
    assert!(matches!(
        project.read(&named("doc/new"), None, None).await,
        Err(ProjectError::Rejected(Rejection::NotFound { .. }))
    ));
    // By id it is still there.
    let removed = project.read(&doc.into(), None, None).await.unwrap();
    assert_eq!(removed.document.removed.as_deref(), Some("obsolete"));

    let (usurper, _) = ids(&project
        .create(&writer, new(Kind::Doc, "new", "usurper\n"))
        .await
        .unwrap());
    assert!(matches!(
        project.restore(&writer, doc, None).await,
        Err(ProjectError::Rejected(Rejection::RestoreSlugTaken { by, .. })) if by == usurper
    ));
    let restored = project
        .restore(&writer, doc, Some(slug("back")))
        .await
        .unwrap();
    assert!(restored.warnings.is_empty());
    let view = fixture.view("doc/back.md").await.unwrap();
    assert!(
        view.contains("slug: back") && view.ends_with("two\n"),
        "{view}"
    );
    assert!(
        fixture
            .view("doc/new.md")
            .await
            .unwrap()
            .ends_with("usurper\n")
    );
    let Frontmatter::Document(frontmatter) = project
        .read(&doc.into(), None, None)
        .await
        .unwrap()
        .frontmatter
    else {
        panic!("a Doc has Document frontmatter");
    };
    assert_eq!(frontmatter.slug, slug("back"));
}

#[tokio::test]
async fn no_current_view_is_written_unless_the_client_should() {
    let fixture = Fixture::memory().await;
    let store = Arc::new(Rigged {
        current_view: CurrentViewSupport::None,
        failing_checkpoints: true,
        ..Rigged::new(fixture.store.clone())
    });
    let project = Project::open(store, id())
        .await
        .unwrap()
        .with_checkpoint_interval(NonZeroU64::MIN);
    // A failure after the commit is a warning, not an error.
    let committed = project
        .create(&detached(), new(Kind::Doc, "a", ""))
        .await
        .unwrap();
    assert!(matches!(
        committed.warnings.as_slice(),
        [Warning::Checkpoint(_)]
    ));
    assert_eq!(project.state().await.head(), Some(Seq(1)));
}

#[tokio::test]
async fn journals_default_to_the_branch() {
    let git = GitRepo::new();
    git.git(&["checkout", "--quiet", "-b", "feat/Auth_v2"]);
    let fixture = Fixture::folder().await;
    let project = fixture.open().await;
    let context = git.context();
    let (journal, first) = ids(&project
        .append_journal(&context, note(None, "Started. <repo:src/auth.rs>\n"))
        .await
        .unwrap());
    let correction = NewEntry {
        corrects: Some(first),
        tags: vec!["fix".to_owned()],
        ..note(None, "Actually finished.\n")
    };
    let (same, second) = ids(&project.append_journal(&context, correction).await.unwrap());
    assert_eq!(same, journal);

    let read = project
        .read(&named("journal/feat-auth-v2"), None, Some(&git.repo()))
        .await
        .unwrap();
    assert_eq!(read.document.title, "feat/Auth_v2");
    assert_eq!(read.revision, second);
    let Frontmatter::JournalEntry(frontmatter) = read.frontmatter else {
        panic!("a Journal reads as an Entry");
    };
    assert_eq!(frontmatter.corrects, Some(first));
    assert_eq!(frontmatter.tags, ["fix"]);
    let earlier = project
        .read(&journal.into(), Some(first), Some(&git.repo()))
        .await
        .unwrap();
    assert_eq!(earlier.references[0].staleness, Staleness::Fresh);

    // One file per Entry, named so that they list in order.
    let views = fixture.views("journal/feat-auth-v2");
    let [started, finished] = views.as_slice() else {
        panic!("one view per Entry: {views:?}");
    };
    assert!(started.0.ends_with(&format!("-{first}.md")), "{started:?}");
    assert!(started.1.contains("Started."));
    assert!(finished.0.ends_with(&format!("-{second}.md")));
    assert!(finished.1.contains(&format!("corrects: {first}")));
    assert!(finished.1.ends_with("Actually finished.\n"));
    assert_eq!(fixture.view("journal/feat-auth-v2.md").await, None);

    project
        .remove(&context, &journal.into(), second, "done")
        .await
        .unwrap();
    assert!(fixture.views("journal/feat-auth-v2").is_empty());
    project.restore(&context, journal, None).await.unwrap();
    assert_eq!(fixture.views("journal/feat-auth-v2"), views);

    let topic = project
        .append_journal(&detached(), note(Some("journal/release"), "A topic.\n"))
        .await
        .unwrap();
    assert_ne!(ids(&topic).0, journal);
    assert!(matches!(
        project.append_journal(&detached(), note(None, "?")).await,
        Err(ProjectError::Rejected(Rejection::Invalid(_)))
    ));
    git.git(&["checkout", "--quiet", "--detach"]);
    assert!(matches!(
        project.append_journal(&context, note(None, "?")).await,
        Err(ProjectError::Rejected(Rejection::Invalid(_)))
    ));
    assert!(matches!(
        project
            .append_journal(&context, note(Some("doc/release"), "?"))
            .await,
        Err(ProjectError::Rejected(Rejection::NotFound { .. }))
    ));
}

/// Two handles on one Store that have both seen the same log.
async fn two_handles(store: Arc<dyn Store>) -> (Arc<Project>, Arc<Project>) {
    let open = || async { Arc::new(Project::open(store.clone(), id()).await.unwrap()) };
    (open().await, open().await)
}

async fn revise_race(fixture: Fixture) {
    let (doc, base) = ids(&fixture
        .open()
        .await
        .create(&detached(), new(Kind::Doc, "auth", "v1"))
        .await
        .unwrap());
    let rigged = Rigged::racing(fixture.store.clone());
    let (left, right) = two_handles(rigged.clone()).await;
    let target = DocRef::Id(doc);
    let writer = detached();
    let (a, b) = tokio::join!(
        left.revise(&writer, &target, edit(base, "left")),
        right.revise(&writer, &target, edit(base, "right")),
    );
    assert_eq!(rigged.lost.load(Ordering::SeqCst), 1);
    let (won, lost) = match (a, b) {
        (Ok(won), Err(lost)) | (Err(lost), Ok(won)) => (won, lost),
        other => panic!("exactly one must win: {other:?}"),
    };
    let (_, winner) = ids(&won);
    assert!(
        matches!(
            lost,
            ProjectError::Rejected(Rejection::Conflict { current, .. }) if current == winner
        ),
        "{lost:?}"
    );
}

async fn slug_race(fixture: Fixture) {
    let rigged = Rigged::racing(fixture.store.clone());
    let (left, right) = two_handles(rigged.clone()).await;
    let writer = detached();
    let (a, b) = tokio::join!(
        left.create(&writer, new(Kind::Doc, "auth", "left")),
        right.create(&writer, new(Kind::Doc, "auth", "right")),
    );
    assert_eq!(rigged.lost.load(Ordering::SeqCst), 1);
    let (won, lost) = match (a, b) {
        (Ok(won), Err(lost)) | (Err(lost), Ok(won)) => (won, lost),
        other => panic!("exactly one must win: {other:?}"),
    };
    let (winner, _) = ids(&won);
    assert!(
        matches!(
            lost,
            ProjectError::Rejected(Rejection::SlugTaken { by, .. }) if by == winner
        ),
        "{lost:?}"
    );
}

async fn concurrent_appends(fixture: Fixture) {
    let rigged = Rigged::racing(fixture.store.clone());
    let (left, right) = two_handles(rigged.clone()).await;
    let tasks: Vec<_> = (0..20)
        .map(|n| {
            let project = if n % 2 == 0 { &left } else { &right }.clone();
            tokio::spawn(async move {
                project
                    .append_journal(&detached(), note(Some("journal/main"), &format!("{n}\n")))
                    .await
            })
        })
        .collect();
    let mut seqs = Vec::new();
    let mut journals = HashSet::new();
    for task in tasks {
        let committed = task.await.unwrap().unwrap();
        seqs.push(committed.entry.seq.0);
        journals.insert(committed.entry.change.doc().unwrap());
    }
    seqs.sort_unstable();
    assert_eq!(seqs, (1..=20).collect::<Vec<_>>());
    assert_eq!(journals.len(), 1);
    // Both first appends tried to create the Journal; the loser appended to the winner's.
    assert!(rigged.lost.load(Ordering::SeqCst) >= 1);
    let state = full_replay(fixture.store.as_ref()).await;
    let journal = state.documents().next().unwrap();
    assert_eq!(journal.revisions.len(), 20);
    left.sync().await.unwrap();
    assert_eq!(left.state().await, state);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_handles_revising_one_base_get_one_conflict() {
    revise_race(Fixture::memory().await).await;
    revise_race(Fixture::folder().await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_handles_claiming_one_slug_get_one_rejection() {
    slug_race(Fixture::memory().await).await;
    slug_race(Fixture::folder().await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_journal_appends_from_two_handles_all_succeed() {
    concurrent_appends(Fixture::memory().await).await;
    concurrent_appends(Fixture::folder().await).await;
}

#[tokio::test]
async fn commit_attempts_are_bounded() {
    let fixture = Fixture::memory().await;
    let store = Arc::new(Rigged {
        always_taken: true,
        ..Rigged::new(fixture.store.clone())
    });
    let project = Project::open(store, id()).await.unwrap();
    assert!(matches!(
        project.create(&detached(), new(Kind::Doc, "a", "")).await,
        Err(ProjectError::Contended(_))
    ));
}

#[tokio::test]
async fn a_checkpoint_plus_the_tail_equals_a_full_replay() {
    let fixture = Fixture::folder().await;
    let project = fixture
        .open()
        .await
        .with_checkpoint_interval(NonZeroU64::new(3).unwrap());
    let writer = detached();
    let secret = "THISBODYMUSTNEVERAPPEARINACHECKPOINT";
    let (doc, first) = ids(&project
        .create(&writer, new(Kind::Doc, "a", secret))
        .await
        .unwrap());
    let mut rename = edit(first, secret);
    rename.slug = Some(slug("b"));
    let (_, second) = ids(&project.revise(&writer, &doc.into(), rename).await.unwrap());
    project
        .append_journal(&writer, note(Some("journal/main"), secret))
        .await
        .unwrap();
    project
        .remove(&writer, &doc.into(), second, "obsolete")
        .await
        .unwrap();
    project.restore(&writer, doc, None).await.unwrap();
    for n in 0..3 {
        project
            .append_journal(&writer, note(Some("journal/main"), &n.to_string()))
            .await
            .unwrap();
    }
    assert_eq!(
        fixture.store.checkpoints(&id()).await.unwrap(),
        [Seq(3), Seq(6)]
    );
    let bytes = fixture
        .store
        .checkpoint(&id(), Seq(6))
        .await
        .unwrap()
        .unwrap();
    let json = String::from_utf8(zstd::decode_all(&bytes[..]).unwrap()).unwrap();
    assert!(!json.contains(secret));

    let fresh = fixture.open().await;
    assert!(fresh.open_warning().is_none());
    let replayed = full_replay(fixture.store.as_ref()).await;
    assert_eq!(fresh.state().await, replayed);
    assert_eq!(project.state().await, replayed);
    assert_eq!(replayed.head(), Some(Seq(8)));
    assert_eq!(
        replayed.to_checkpoint().unwrap(),
        fresh.state().await.to_checkpoint().unwrap()
    );
    // The same log gives the same Checkpoint, byte for byte.
    let mut again = ProjectState::default();
    for entry in fixture.store.entries_since(&id(), None, 6).await.unwrap() {
        again.apply(&entry).unwrap();
    }
    assert_eq!(again.to_checkpoint().unwrap(), bytes);
    // An earlier state is the same whether or not a Checkpoint shortens the way to it.
    let mut earlier = ProjectState::default();
    for entry in fixture.store.entries_since(&id(), None, 8).await.unwrap() {
        earlier.apply(&entry).unwrap();
        assert_eq!(fresh.state_as_of(entry.seq).await.unwrap(), earlier);
    }
    assert!(matches!(
        fresh.state_as_of(Seq(9)).await,
        Err(ProjectError::MissingEntry(Seq(9)))
    ));

    fixture
        .store
        .put_checkpoint(&id(), Seq(7), Bytes::from_static(b"garbage"))
        .await
        .unwrap();
    let recovered = fixture.open().await;
    assert!(matches!(
        recovered.open_warning(),
        Some(Warning::UnusableCheckpoint { seq: Seq(7), .. })
    ));
    assert_eq!(recovered.state().await, replayed);
}

#[tokio::test]
async fn an_entry_from_a_newer_version_halts_replay() {
    type Alter = fn(&mut serde_json::Value);
    let alterations: [Alter; 4] = [
        |entry| entry["change"]["op"] = "teleport".into(),
        |entry| entry["format"] = 2.into(),
        |entry| entry["change"]["kind"] = "plan".into(),
        |entry| entry["change"]["added_later"] = true.into(),
    ];
    for alter in alterations {
        let objects = Arc::new(InMemory::new());
        let store: Arc<dyn Store> = Arc::new(
            ObjectBackend::open(objects.clone(), "memory")
                .await
                .unwrap(),
        );
        let writer = Project::open(store.clone(), id()).await.unwrap();
        writer
            .create(&detached(), new(Kind::Doc, "a", ""))
            .await
            .unwrap();
        let reader = Project::open(store.clone(), id()).await.unwrap();
        for name in ["b", "c", "d"] {
            writer
                .create(&detached(), new(Kind::Doc, name, ""))
                .await
                .unwrap();
        }
        let key = Path::from(format!("projects/demo/log/{}.json", Seq(3).key()));
        let bytes = objects.get(&key).await.unwrap().bytes().await.unwrap();
        let mut entry: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        alter(&mut entry);
        objects.put(&key, entry.to_string().into()).await.unwrap();

        let halted = |result: std::result::Result<(), ProjectError>| {
            assert!(
                matches!(result, Err(ProjectError::Halted { seq: Seq(3), .. })),
                "{result:?}"
            );
        };
        halted(reader.sync().await.map(drop));
        // Everything before the unknown entry is replayed, and nothing after it.
        assert_eq!(reader.state().await.head(), Some(Seq(2)));
        halted(
            reader
                .create(&detached(), new(Kind::Doc, "e", ""))
                .await
                .map(drop),
        );
        // A fresh handle opens, reads up to the halt, and refuses to write.
        let fresh = Project::open(store.clone(), id()).await.unwrap();
        assert_eq!(
            fresh.sync_readable().await.unwrap().map(|halt| halt.seq),
            Some(Seq(3))
        );
        let read = fresh.read(&named("doc/b"), None, None).await.unwrap();
        assert_eq!(read.as_of, Seq(2));
        assert_eq!(fresh.history(&named("doc/a")).await.unwrap().len(), 1);
        halted(
            fresh
                .create(&detached(), new(Kind::Doc, "e", ""))
                .await
                .map(drop),
        );
        assert!(store.entry(&id(), Seq(5)).await.unwrap().is_none());
    }
}

#[tokio::test]
async fn the_log_stores_typed_operations() {
    let fixture = Fixture::memory().await;
    fixture
        .open()
        .await
        .append_journal(&detached(), note(Some("journal/main"), "x"))
        .await
        .unwrap();
    let entry = fixture.store.entry(&id(), Seq(1)).await.unwrap().unwrap();
    assert!(matches!(
        entry.change,
        Change::AppendJournal {
            create_journal: Some(_),
            ..
        }
    ));
    let json = serde_json::to_value(&entry).unwrap();
    assert_eq!(json["change"]["op"], "append_journal");
    assert_eq!(json["envelope"]["author"]["name"], "Test");
    assert!(json["envelope"]["at"].as_str().unwrap().ends_with('Z'));
}

const SECRET: &str = "THISISAVERYLONGANDVERYOBVIOUSTESTVALUE";

#[tokio::test]
async fn checkpoints_never_hold_a_body_and_remember_erasures() {
    let fixture = Fixture::folder().await;
    let project = fixture
        .open()
        .await
        .with_checkpoint_interval(NonZeroU64::MIN);
    let writer = detached();
    let (doc, first) = ids(&project
        .create(&writer, new(Kind::Doc, "keys", SECRET))
        .await
        .unwrap());
    ids(&project
        .revise(&writer, &doc.into(), edit(first, "rotated"))
        .await
        .unwrap());
    project
        .erase(&writer, &doc.into(), first, None)
        .await
        .unwrap();
    for seq in fixture.store.checkpoints(&id()).await.unwrap() {
        let bytes = fixture.store.checkpoint(&id(), seq).await.unwrap().unwrap();
        let json = zstd::decode_all(&bytes[..]).unwrap();
        assert!(!String::from_utf8(json).unwrap().contains(SECRET), "{seq}");
    }
    // A new client starts from the latest Checkpoint.
    let reading = fixture
        .open()
        .await
        .read(&doc.into(), Some(first), None)
        .await
        .unwrap();
    assert!(reading.erased.is_some() && reading.body.is_empty());
    // A client that has not heard yet finds the content gone, and then why.
    let stale = project.read_synced(&doc.into(), Some(first), None).await;
    assert!(stale.unwrap().erased.is_some());
}

#[tokio::test]
async fn a_reader_that_has_not_synced_learns_of_an_erasure() {
    let fixture = Fixture::memory().await;
    let project = fixture.open().await;
    let writer = detached();
    let (journal, entry) = ids(&project
        .append_journal(&writer, note(Some("journal/work"), SECRET))
        .await
        .unwrap());
    let behind = fixture.open().await;
    project
        .erase(&writer, &journal.into(), entry, None)
        .await
        .unwrap();
    let reading = behind
        .read_synced(&journal.into(), None, None)
        .await
        .unwrap();
    assert!(reading.erased.is_some() && reading.body.is_empty());
}

#[tokio::test]
async fn an_erasure_the_store_cannot_finish_says_so_and_can_be_run_again() {
    let fixture = Fixture::folder().await;
    let rigged = Arc::new(Rigged::new(fixture.store.clone()));
    let project = Project::open(rigged.clone(), id()).await.unwrap();
    let writer = detached();
    let (journal, entry) = ids(&project
        .append_journal(&writer, note(Some("journal/work"), SECRET))
        .await
        .unwrap());
    rigged.failing_erasure.store(true, Ordering::SeqCst);
    let error = project
        .erase(&writer, &journal.into(), entry, None)
        .await
        .unwrap_err();
    assert!(
        matches!(error, ProjectError::ErasureIncomplete { seq: Seq(2), .. }),
        "{error}"
    );
    // The entry stands, so nothing shows the content, though the object is still there.
    let reading = project.read(&journal.into(), None, None).await.unwrap();
    assert!(reading.erased.is_some() && reading.body.is_empty());
    let demo = id();
    let object = || fixture.store.revision(&demo, journal, entry);
    assert!(object().await.unwrap().is_some());

    rigged.failing_erasure.store(false, Ordering::SeqCst);
    let done = project
        .erase(&writer, &journal.into(), entry, None)
        .await
        .unwrap();
    assert_eq!(done.entry.seq, Seq(2));
    assert!(matches!(
        done.warnings[..],
        [Warning::AlreadyErased(Seq(2))]
    ));
    assert!(object().await.unwrap().is_none());
    assert!(fixture.views("journal/work").is_empty());
}

#[tokio::test]
async fn erasing_clears_views_left_under_a_former_slug() {
    let fixture = Fixture::folder().await;
    let rigged = Arc::new(Rigged::new(fixture.store.clone()));
    let project = Project::open(rigged, id()).await.unwrap();
    let writer = detached();
    let (doc, first) = ids(&project
        .create(&writer, new(Kind::Doc, "old-name", SECRET))
        .await
        .unwrap());
    let root = fixture._temp.as_ref().unwrap().path();
    let former = root.join("projects/demo/current/doc/old-name.md");
    let left = std::fs::read(&former).unwrap();
    project
        .revise(
            &writer,
            &doc.into(),
            Revise {
                slug: Some(slug("new-name")),
                ..edit(first, "rotated")
            },
        )
        .await
        .unwrap();
    // As when the rewrite that should have removed it failed.
    std::fs::write(&former, left).unwrap();
    project
        .erase(&writer, &doc.into(), first, None)
        .await
        .unwrap();
    assert!(!former.exists());
    let shown = fixture.view("doc/new-name.md").await.unwrap();
    assert!(shown.ends_with("rotated"), "{shown}");
}

#[tokio::test]
async fn sweeping_never_takes_what_the_log_names() {
    let fixture = Fixture::folder().await;
    let project = fixture
        .open()
        .await
        .with_checkpoint_interval(NonZeroU64::MIN);
    let writer = detached();
    let (doc, first) = ids(&project
        .create(&writer, new(Kind::Doc, "a", "one"))
        .await
        .unwrap());
    let mut base = first;
    for body in ["two", "three", "four"] {
        base = ids(&project
            .revise(&writer, &doc.into(), edit(base, body))
            .await
            .unwrap())
        .1;
    }
    // With no grace at all, every Revision named by the log still stays.
    tokio::time::sleep(Duration::from_millis(20)).await;
    let report = project.sweep(Duration::ZERO, false).await.unwrap();
    assert_eq!(report.revisions, []);
    assert_eq!(report.checkpoints, [Seq(1)]);
    assert_eq!(
        fixture.store.checkpoints(&id()).await.unwrap(),
        [Seq(2), Seq(3), Seq(4)]
    );
    let reading = fixture
        .open()
        .await
        .read(&doc.into(), Some(first), None)
        .await
        .unwrap();
    assert_eq!(reading.body, "one");
}
