use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use annals_core::change::{Author, Change, RevisionEnvelope};
use annals_core::credentials::{CredentialsConfig, EnvCredentials, Host, StoreCredentials};
use annals_core::document::{DocRef, Kind, Slug};
use annals_core::project::{NewDocument, NewEntry, Project, ProjectError, WriteContext};
use annals_core::store::{
    Addressing, AppendOutcome, Batch, CurrentViewChange, DocId, ENTRY_FORMAT, Entry, GitBackend,
    GitLocation, LAYOUT_VERSION, ObjectBackend, ProjectId, RevId, S3Location, S3Settings, Seq,
    Store, StoreError, open_s3, open_store, s3_objects,
};
use annals_git::{Base, FileChange, Mirror, PushOutcome};
use async_trait::async_trait;
use bytes::Bytes;
use futures::TryStreamExt;
use futures::stream::BoxStream;
use jiff::Timestamp;
use object_store::local::LocalFileSystem;
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    ObjectStoreExt, PutMode, PutMultipartOptions, PutOptions, PutPayload, PutResult,
};
use serde_json::json;
use tempfile::TempDir;
use ulid::Ulid;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

enum Fixture {
    Memory(Arc<InMemory>),
    Folder(TempDir),
    /// A fresh prefix in a MinIO bucket.
    Minio(Minio),
    Git(GitRemote),
}

/// A bare repository, and a place for copies of it.
struct GitRemote {
    dir: TempDir,
}

impl GitRemote {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let remote = Self { dir };
        remote.git(&["init", "--quiet", "--bare", "."]);
        remote
    }

    fn path(&self) -> std::path::PathBuf {
        self.dir.path().join("remote.git")
    }

    fn location(&self) -> GitLocation {
        GitLocation::from_clone_url(self.path().to_str().unwrap(), None).unwrap()
    }

    fn git(&self, args: &[&str]) -> std::process::Output {
        fs::create_dir_all(self.path()).unwrap();
        std::process::Command::new("git")
            .arg("-C")
            .arg(self.path())
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap()
    }

    /// Opened from a copy of its own, as another machine would.
    async fn open(&self) -> GitBackend {
        let mirrors = self.dir.path().join(Ulid::generate().to_string());
        GitBackend::open(&self.location(), &mirrors, true)
            .await
            .unwrap()
            .unwrap()
    }

    fn commit(&self, path: &str, content: &str) {
        let mirror = Mirror::open(
            self.dir.path().join("behind"),
            self.path().to_str().unwrap(),
            "annals",
        )
        .unwrap();
        let lock = mirror.lock().unwrap();
        let tip = mirror.fetch(&lock).unwrap();
        let base = tip.as_deref().map_or(Base::Nothing, Base::Commit);
        let change = FileChange::Put {
            path: path.to_owned(),
            bytes: content.into(),
        };
        let commit = mirror
            .commit(
                &lock,
                base,
                &[change],
                ("Test", "test@example.invalid"),
                "x",
            )
            .unwrap()
            .unwrap();
        let pushed = mirror.push(&lock, &commit, tip.as_deref()).unwrap();
        assert_eq!(pushed, PushOutcome::Accepted);
    }
}

struct Minio {
    location: S3Location,
    settings: S3Settings,
}

/// The server `scripts/test-minio.sh` starts, or any other S3 service named the same way.
fn setting(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| {
        panic!("{name} is not set. Run the MinIO tests with scripts/test-minio.sh")
    })
}

impl Minio {
    fn new() -> Self {
        let url = format!(
            "s3://{}/conformance/{}",
            setting("ANNALS_MINIO_BUCKET"),
            Ulid::generate()
        );
        Self {
            location: S3Location::parse(&url).unwrap(),
            settings: S3Settings {
                endpoint: Some(setting("ANNALS_MINIO_ENDPOINT")),
                region: Some("us-east-1".to_owned()),
                addressing: Addressing::Path,
            },
        }
    }

    /// The credentials a User Config naming these environment variables would give.
    fn credentials(&self, host: Host) -> Arc<StoreCredentials> {
        let names = EnvCredentials {
            access_key_id: "ANNALS_MINIO_ACCESS_KEY".to_owned(),
            secret_access_key: "ANNALS_MINIO_SECRET_KEY".to_owned(),
            session_token: None,
        };
        Arc::new(StoreCredentials::new(
            CredentialsConfig::Env(names),
            self.location.scope(),
            "minio",
            None,
            Arc::new(host),
        ))
    }

    async fn open(&self) -> ObjectBackend {
        open_s3(
            &self.location,
            &self.settings,
            self.credentials(Host::current()),
            true,
        )
        .await
        .unwrap()
        .unwrap()
    }

    fn raw(&self) -> Arc<dyn ObjectStore> {
        s3_objects(
            &self.location,
            &self.settings,
            self.credentials(Host::current()),
        )
        .unwrap()
    }
}

impl Fixture {
    fn memory() -> Self {
        Self::Memory(Arc::new(InMemory::new()))
    }

    fn folder() -> Self {
        Self::Folder(tempfile::tempdir().unwrap())
    }

    fn minio() -> Self {
        Self::Minio(Minio::new())
    }

    fn git() -> Self {
        Self::Git(GitRemote::new())
    }

    /// Opens the same underlying Store each time.
    async fn open(&self) -> Arc<dyn Store> {
        match self {
            Self::Memory(objects) => Arc::new(
                ObjectBackend::open(objects.clone(), "memory")
                    .await
                    .unwrap(),
            ),
            Self::Folder(dir) => {
                let folder = dir.path().to_path_buf();
                Arc::new(ObjectBackend::open_folder(folder).await.unwrap())
            }
            Self::Minio(minio) => Arc::new(minio.open().await),
            Self::Git(remote) => Arc::new(remote.open().await),
        }
    }

    /// Direct access to the objects, behind the Store's back.
    fn raw(&self) -> Arc<dyn ObjectStore> {
        match self {
            Self::Memory(objects) => objects.clone(),
            Self::Folder(dir) => Arc::new(LocalFileSystem::new_with_prefix(dir.path()).unwrap()),
            Self::Minio(minio) => minio.raw(),
            Self::Git(_) => panic!("a git Store holds no objects"),
        }
    }

    async fn write(&self, key: &str, content: String) {
        match self {
            Self::Git(remote) => remote.commit(key, &content),
            _ => drop(
                self.raw()
                    .put(&Path::from(key), content.into())
                    .await
                    .unwrap(),
            ),
        }
    }

    async fn read(&self, key: &str) -> Option<Bytes> {
        if let Self::Git(remote) = self {
            let shown = remote.git(&["cat-file", "blob", &format!("annals:{key}")]);
            return shown.status.success().then(|| shown.stdout.into());
        }
        match self.raw().get(&Path::from(key)).await {
            Ok(found) => Some(found.bytes().await.unwrap()),
            Err(object_store::Error::NotFound { .. }) => None,
            Err(error) => panic!("{error}"),
        }
    }
}

fn project() -> ProjectId {
    ProjectId::new("github.com/huijiro/mcp-docs").unwrap()
}

fn entry(seq: u64) -> Entry {
    Entry {
        format: ENTRY_FORMAT,
        seq: Seq(seq),
        write_id: Ulid::generate(),
        change: Change::Remove {
            doc: DocId::generate(),
            base: RevId::generate(),
            reason: "THISISAVERYLONGANDVERYOBVIOUSTESTVALUE".to_owned(),
        },
        envelope: RevisionEnvelope {
            author: Author {
                name: "Test".to_owned(),
                email: "test@example.invalid".to_owned(),
            },
            at: Timestamp::UNIX_EPOCH,
            repo: None,
            branch: None,
            head: None,
            base_revision: None,
            pins: Vec::new(),
            dirty: false,
            imported: None,
        },
    }
}

fn body(text: &str) -> Bytes {
    Bytes::copy_from_slice(text.as_bytes())
}

async fn marker_keeps_its_id(fixture: Fixture) {
    let first = fixture.open().await;
    assert_eq!(first.layout_version(), LAYOUT_VERSION);
    assert!(!first.read_only());
    assert_eq!(fixture.open().await.id(), first.id());

    let marker: serde_json::Value =
        serde_json::from_slice(&fixture.read("annals.json").await.unwrap()).unwrap();
    assert_eq!(
        marker,
        json!({ "store_id": first.id(), "layout_version": 1 })
    );
}

async fn racing_creators_agree(fixture: Fixture) {
    let fixture = Arc::new(fixture);
    let mut tasks = Vec::new();
    for _ in 0..16 {
        let fixture = fixture.clone();
        tasks.push(tokio::spawn(async move { fixture.open().await.id() }));
    }
    let mut ids = HashSet::new();
    for task in tasks {
        ids.insert(task.await.unwrap());
    }
    assert_eq!(ids.len(), 1);
}

async fn newer_layout_is_read_only(fixture: Fixture) {
    let project = project();
    let store = fixture.open().await;
    store.append(&project, &entry(1), &[]).await.unwrap();
    let marker = json!({ "store_id": store.id(), "layout_version": 2, "added_later": true });
    fixture.write("annals.json", marker.to_string()).await;

    let newer = fixture.open().await;
    assert!(newer.read_only());
    assert_eq!(newer.layout_version(), 2);
    assert_eq!(newer.id(), store.id());
    assert!(newer.entry(&project, Seq(1)).await.unwrap().is_some());

    let refused = [
        newer.probe().await.map(drop),
        newer.append(&project, &entry(2), &[]).await.map(drop),
        newer.put_checkpoint(&project, Seq(1), body("c")).await,
        newer.write_current_view(&project, &[]).await,
        newer
            .sweep(&project, &HashSet::new(), DAY, false)
            .await
            .map(drop),
    ];
    for result in refused {
        assert!(matches!(
            result,
            Err(StoreError::NewerLayout {
                found: 2,
                supported: LAYOUT_VERSION
            })
        ));
    }
    assert!(newer.entry(&project, Seq(2)).await.unwrap().is_none());
}

async fn append_and_read_back(fixture: Fixture) {
    let project = project();
    let store = fixture.open().await;
    let (doc, rev) = (DocId::generate(), RevId::generate());
    let first = entry(1);
    let outcome = store
        .append(&project, &first, &[(doc, rev, body("# Hello"))])
        .await
        .unwrap();
    assert_eq!(outcome, AppendOutcome::Appended);
    assert_eq!(
        store.entry(&project, Seq(1)).await.unwrap(),
        Some(first.clone())
    );
    assert_eq!(
        store.revision(&project, doc, rev).await.unwrap(),
        Some(body("# Hello"))
    );
    assert_eq!(
        store
            .revision(&project, doc, RevId::generate())
            .await
            .unwrap(),
        None
    );
    let prefix = "projects/github.com/huijiro/mcp-docs";
    assert!(
        fixture
            .read(&format!("{prefix}/log/00000000000000000001.json"))
            .await
            .is_some()
    );
    assert!(
        fixture
            .read(&format!("{prefix}/revisions/{doc}/{rev}.md"))
            .await
            .is_some()
    );

    // Repeating an append finds our own write id; another writer's does not match.
    assert_eq!(
        store.append(&project, &first, &[]).await.unwrap(),
        AppendOutcome::Appended
    );
    assert_eq!(
        store.append(&project, &entry(1), &[]).await.unwrap(),
        AppendOutcome::SeqTaken
    );
    assert!(matches!(
        store.append(&project, &entry(0), &[]).await,
        Err(StoreError::InvalidKey { .. })
    ));

    for seq in [2, 3, 5] {
        store.append(&project, &entry(seq), &[]).await.unwrap();
    }
    let seqs = |entries: Vec<Entry>| entries.iter().map(|e| e.seq.0).collect::<Vec<_>>();
    let all = store.entries_since(&project, None, 100).await.unwrap();
    assert_eq!(seqs(all), [1, 2, 3], "stops at the first gap");
    let page = store
        .entries_since(&project, Some(Seq(1)), 1)
        .await
        .unwrap();
    assert_eq!(seqs(page), [2]);
    let none = store
        .entries_since(&project, Some(Seq(u64::MAX)), 10)
        .await
        .unwrap();
    assert!(none.is_empty());
}

async fn concurrent_appends_have_one_winner(fixture: Fixture) {
    let project = project();
    let store = Arc::new(fixture.open().await);
    let mut tasks = Vec::new();
    for _ in 0..16 {
        let (store, project) = (store.clone(), project.clone());
        tasks.push(tokio::spawn(async move {
            let entry = entry(1);
            let outcome = store.append(&project, &entry, &[]).await.unwrap();
            (entry.write_id, outcome)
        }));
    }
    let mut winners = Vec::new();
    for task in tasks {
        let (write_id, outcome) = task.await.unwrap();
        if outcome == AppendOutcome::Appended {
            winners.push(write_id);
        }
    }
    assert_eq!(winners.len(), 1);
    let committed = store.entry(&project, Seq(1)).await.unwrap().unwrap();
    assert_eq!(committed.write_id, winners[0]);
}

async fn retrying_appends_stay_dense(fixture: Fixture) {
    let project = project();
    let store = Arc::new(fixture.open().await);
    let mut tasks = Vec::new();
    for _ in 0..16 {
        let (store, project) = (store.clone(), project.clone());
        tasks.push(tokio::spawn(async move {
            let mut entry = entry(1);
            while store.append(&project, &entry, &[]).await.unwrap() == AppendOutcome::SeqTaken {
                entry.seq = entry.seq.next().unwrap();
            }
            entry.write_id
        }));
    }
    let mut written = HashSet::new();
    for task in tasks {
        written.insert(task.await.unwrap());
    }
    let log = store.entries_since(&project, None, 100).await.unwrap();
    let seqs: Vec<u64> = log.iter().map(|e| e.seq.0).collect();
    assert_eq!(seqs, (1..=16).collect::<Vec<_>>());
    let logged: HashSet<Ulid> = log.iter().map(|e| e.write_id).collect();
    assert_eq!(logged, written);
}

async fn checkpoints_are_sorted_and_create_only(fixture: Fixture) {
    let project = project();
    let store = fixture.open().await;
    assert!(store.checkpoints(&project).await.unwrap().is_empty());
    for seq in [3000, 1000, 10_000, 2000] {
        store
            .put_checkpoint(&project, Seq(seq), body(&seq.to_string()))
            .await
            .unwrap();
    }
    store
        .put_checkpoint(&project, Seq(1000), body("duplicate"))
        .await
        .unwrap();
    assert_eq!(
        store.checkpoints(&project).await.unwrap(),
        [Seq(1000), Seq(2000), Seq(3000), Seq(10_000)]
    );
    assert_eq!(
        store.checkpoint(&project, Seq(1000)).await.unwrap(),
        Some(body("1000"))
    );
    assert_eq!(store.checkpoint(&project, Seq(4000)).await.unwrap(), None);
}

async fn current_view_puts_and_deletes(fixture: Fixture) {
    let project = project();
    let store = fixture.open().await;
    let prefix = "projects/github.com/huijiro/mcp-docs/current";
    let put = |path: &str, text: &str| CurrentViewChange::Put {
        path: path.to_owned(),
        bytes: body(text),
    };
    let delete = |path: &str| CurrentViewChange::Delete {
        path: path.to_owned(),
    };
    store
        .write_current_view(&project, &[put("adr/old.md", "one")])
        .await
        .unwrap();
    store
        .write_current_view(
            &project,
            &[
                delete("adr/old.md"),
                put("adr/new.md", "two"),
                put("adr/new.md", "three"),
                delete("doc/never-written.md"),
            ],
        )
        .await
        .unwrap();
    assert_eq!(fixture.read(&format!("{prefix}/adr/old.md")).await, None);
    assert_eq!(
        fixture.read(&format!("{prefix}/adr/new.md")).await,
        Some(body("three"))
    );

    for bad in [
        "",
        "/doc/a.md",
        "doc//a.md",
        "../log/a",
        "doc/a.md#1",
        "a\\b",
    ] {
        let result = store
            .write_current_view(&project, &[delete("adr/new.md"), put(bad, "x")])
            .await;
        assert!(
            matches!(result, Err(StoreError::InvalidKey { .. })),
            "{bad:?}"
        );
    }
    assert!(
        fixture
            .read(&format!("{prefix}/adr/new.md"))
            .await
            .is_some(),
        "nothing is applied when any path is invalid"
    );
}

async fn sweep_deletes_only_old_orphans(fixture: Fixture) {
    let project = ProjectId::new("demo").unwrap();
    let nested = ProjectId::new("demo/revisions/nested").unwrap();
    let store = fixture.open().await;
    let kept = (DocId::generate(), RevId::generate());
    let orphan = (DocId::generate(), RevId::generate());
    let other = (DocId::generate(), RevId::generate());
    store
        .append(&project, &entry(1), &[(kept.0, kept.1, body("kept"))])
        .await
        .unwrap();
    // Losing a sequence number is how orphans arise.
    let lost = store
        .append(&project, &entry(1), &[(orphan.0, orphan.1, body("lost"))])
        .await
        .unwrap();
    assert_eq!(lost, AppendOutcome::SeqTaken);
    store
        .append(&nested, &entry(1), &[(other.0, other.1, body("other"))])
        .await
        .unwrap();
    let referenced = HashSet::from([kept]);

    let young = store
        .sweep(&project, &referenced, DAY, false)
        .await
        .unwrap();
    assert!(young.revisions.is_empty());

    tokio::time::sleep(Duration::from_millis(50)).await;
    let swept = store
        .sweep(&project, &referenced, Duration::from_millis(10), false)
        .await
        .unwrap();
    assert_eq!(swept.revisions, [orphan]);
    let revision = |p, id: (DocId, RevId)| store.revision(p, id.0, id.1);
    assert!(revision(&project, orphan).await.unwrap().is_none());
    assert!(revision(&project, kept).await.unwrap().is_some());
    assert!(revision(&nested, other).await.unwrap().is_some());
}

async fn erasing_deletes_one_revision_and_may_be_repeated(fixture: Fixture) {
    let store = fixture.open().await;
    let project = project();
    let doc = DocId::generate();
    let (gone, kept) = (RevId::generate(), RevId::generate());
    store
        .append(
            &project,
            &entry(1),
            &[(doc, gone, body("gone")), (doc, kept, body("kept"))],
        )
        .await
        .unwrap();
    for _ in 0..2 {
        store.erase_revision(&project, doc, gone).await.unwrap();
    }
    assert!(store.revision(&project, doc, gone).await.unwrap().is_none());
    assert!(store.revision(&project, doc, kept).await.unwrap().is_some());
}

async fn projects_are_found_by_their_logs_and_revisions(fixture: Fixture) {
    let store = fixture.open().await;
    assert!(store.projects().await.unwrap().is_empty());
    let id = |text: &str| ProjectId::new(text).unwrap();
    // A first write that lost its number leaves a Project with no log.
    for name in [
        "solo",
        "github.com/me/demo",
        "demo",
        "demo/revisions/nested",
    ] {
        store
            .append(
                &id(name),
                &entry(1),
                &[(DocId::generate(), RevId::generate(), body("x"))],
            )
            .await
            .unwrap();
    }
    store
        .put_checkpoint(&id("demo"), Seq(1), body("c"))
        .await
        .unwrap();
    store
        .write_current_view(
            &id("demo"),
            &[CurrentViewChange::Put {
                path: "doc/a.md".to_owned(),
                bytes: body("x"),
            }],
        )
        .await
        .unwrap();
    assert_eq!(
        store.projects().await.unwrap(),
        [
            "demo",
            "demo/revisions/nested",
            "github.com/me/demo",
            "solo"
        ]
        .map(id)
    );
}

async fn sweep_keeps_the_latest_three_checkpoints(fixture: Fixture) {
    let store = fixture.open().await;
    let project = project();
    let orphan = (DocId::generate(), RevId::generate());
    store
        .append(&project, &entry(1), &[(orphan.0, orphan.1, body("x"))])
        .await
        .unwrap();
    for seq in [5, 1, 4, 2, 3] {
        store
            .put_checkpoint(&project, Seq(seq), body("c"))
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let soon = Duration::from_millis(10);
    let planned = store
        .sweep(&project, &HashSet::new(), soon, true)
        .await
        .unwrap();
    assert_eq!(planned.revisions, [orphan]);
    assert_eq!(planned.checkpoints, [Seq(1), Seq(2)]);
    assert_eq!(store.checkpoints(&project).await.unwrap().len(), 5);
    assert!(
        store
            .revision(&project, orphan.0, orphan.1)
            .await
            .unwrap()
            .is_some()
    );

    let swept = store
        .sweep(&project, &HashSet::new(), soon, false)
        .await
        .unwrap();
    assert_eq!(swept, planned);
    assert_eq!(
        store.checkpoints(&project).await.unwrap(),
        [Seq(3), Seq(4), Seq(5)]
    );
    assert!(
        store
            .revision(&project, orphan.0, orphan.1)
            .await
            .unwrap()
            .is_none()
    );
}

async fn probe_succeeds(fixture: Fixture) {
    let store = fixture.open().await;
    let capabilities = store.probe().await.unwrap();
    assert!(capabilities.verified.is_some());
    let left: Vec<_> =
        futures::TryStreamExt::try_collect(fixture.raw().list(Some(&"_probe".into())))
            .await
            .unwrap();
    assert!(left.is_empty());
}

macro_rules! on_git {
    ($($name:ident),+ $(,)?) => {
        mod git {
            $(
                #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
                async fn $name() {
                    super::$name(super::Fixture::git()).await;
                }
            )+
        }
    };
}

// What is left out is about Revisions without an entry, which one commit for both rules out.
on_git!(
    marker_keeps_its_id,
    racing_creators_agree,
    newer_layout_is_read_only,
    append_and_read_back,
    concurrent_appends_have_one_winner,
    retrying_appends_stay_dense,
    checkpoints_are_sorted_and_create_only,
    current_view_puts_and_deletes,
    erasing_deletes_one_revision_and_may_be_repeated,
    projects_are_found_by_their_logs_and_revisions,
);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writers_on_several_machines_share_a_git_store() {
    let remote = Arc::new(GitRemote::new());
    remote.open().await;
    let mut tasks = Vec::new();
    for _ in 0..6 {
        let remote = remote.clone();
        tasks.push(tokio::spawn(async move {
            let store = remote.open().await;
            for _ in 0..3 {
                let mut entry = entry(1);
                while store.append(&project(), &entry, &[]).await.unwrap()
                    == AppendOutcome::SeqTaken
                {
                    entry.seq = entry.seq.next().unwrap();
                }
            }
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    let log = remote
        .open()
        .await
        .entries_since(&project(), None, 100)
        .await
        .unwrap();
    assert_eq!(log.len(), 18);
}

#[tokio::test]
async fn erasing_from_a_git_store_leaves_nothing_in_its_history() {
    const SECRET: &str = "THISISANOBVIOUSTESTBODYTOERASE";
    let remote = GitRemote::new();
    let project = project();
    let (ours, theirs) = (remote.open().await, remote.open().await);
    let (doc, rev, next) = (DocId::generate(), RevId::generate(), RevId::generate());
    let append = |seq, rev, text| {
        let store = &ours;
        let project = &project;
        async move {
            let done = store
                .append(project, &entry(seq), &[(doc, rev, body(text))])
                .await;
            assert_eq!(done.unwrap(), AppendOutcome::Appended);
        }
    };
    append(1, rev, SECRET).await;
    append(2, next, "fine").await;
    // The other machine has the old history too.
    assert_eq!(
        theirs.entries_since(&project, None, 9).await.unwrap().len(),
        2
    );
    ours.erase_revision(&project, doc, rev).await.unwrap();

    let commits = remote.git(&["rev-list", "--count", "annals"]);
    assert_eq!(String::from_utf8_lossy(&commits.stdout).trim(), "1");
    let history = remote.git(&["log", "-p", "annals"]);
    assert!(!String::from_utf8_lossy(&history.stdout).contains(SECRET));

    // Writers that knew the old branch go on from the new one.
    assert_eq!(
        theirs.append(&project, &entry(3), &[]).await.unwrap(),
        AppendOutcome::Appended
    );
    assert_eq!(
        ours.entries_since(&project, None, 9).await.unwrap().len(),
        3
    );
    assert!(theirs.revision(&project, doc, rev).await.unwrap().is_none());
    // Fetching the new branch has rid the other machine's copy of the content too.
    let mut copies = 0;
    for folder in std::fs::read_dir(remote.dir.path()).unwrap() {
        let folder = folder.unwrap().path();
        for copy in std::fs::read_dir(&folder).unwrap() {
            let copy = copy.unwrap().path();
            if !copy.join("HEAD").is_file() {
                continue;
            }
            let objects = std::process::Command::new("git")
                .arg("--git-dir")
                .arg(&copy)
                .args(["cat-file", "--batch-all-objects", "--batch"])
                .output()
                .unwrap();
            assert!(objects.status.success());
            assert!(!String::from_utf8_lossy(&objects.stdout).contains(SECRET));
            copies += 1;
        }
    }
    assert_eq!(copies, 2);
    let commits = remote.git(&["rev-list", "--count", "annals"]);
    assert_eq!(String::from_utf8_lossy(&commits.stdout).trim(), "2");
}

#[tokio::test]
async fn held_writes_are_published_together_or_not_at_all() {
    const SECRET: &str = "THISISANOBVIOUSTESTBODYTOERASE";
    let remote = GitRemote::new();
    let project = project();
    let (ours, theirs) = (remote.open().await, remote.open().await);
    let (doc, rev) = (DocId::generate(), RevId::generate());
    let seen = async |store: &dyn Store| {
        let entries = store.entries_since(&project, None, 9).await.unwrap();
        entries.len()
    };
    let batch = || Batch {
        message: "many at once".to_owned(),
        author: ("Writer".to_owned(), "writer@example.invalid".to_owned()),
    };
    ours.hold_writes(batch()).await.unwrap();
    for seq in 1..=3 {
        let revision = (
            doc,
            if seq == 1 { rev } else { RevId::generate() },
            body(SECRET),
        );
        let revisions = if seq == 1 { vec![revision] } else { Vec::new() };
        ours.append(&project, &entry(seq), &revisions)
            .await
            .unwrap();
    }
    ours.erase_revision(&project, doc, rev).await.unwrap();
    assert_eq!((seen(&ours).await, seen(&theirs).await), (3, 0));
    ours.publish().await.unwrap();
    assert_eq!((seen(&ours).await, seen(&theirs).await), (3, 3));
    let history = remote.git(&["log", "-p", "annals"]);
    assert!(!String::from_utf8_lossy(&history.stdout).contains(SECRET));

    // Another writer came first.
    ours.hold_writes(batch()).await.unwrap();
    ours.append(&project, &entry(4), &[]).await.unwrap();
    ours.append(&project, &entry(5), &[]).await.unwrap();
    theirs.append(&project, &entry(4), &[]).await.unwrap();
    let error = ours.publish().await.unwrap_err();
    assert!(error.to_string().contains("Run it again"), "{error}");
    assert_eq!((seen(&ours).await, seen(&theirs).await), (4, 4));

    // Nothing is held any more.
    ours.publish().await.unwrap();
    ours.append(&project, &entry(5), &[]).await.unwrap();
    assert_eq!(seen(&theirs).await, 5);

    // Many entries are one commit.
    let count = || {
        let counted = remote.git(&["rev-list", "--count", "annals"]);
        let text = String::from_utf8_lossy(&counted.stdout).trim().to_owned();
        text.parse::<u32>().unwrap()
    };
    let before = count();
    ours.hold_writes(batch()).await.unwrap();
    for seq in 6..=8 {
        ours.append(&project, &entry(seq), &[]).await.unwrap();
    }
    ours.publish().await.unwrap();
    assert_eq!((count(), seen(&theirs).await), (before + 1, 8));
    let last = remote.git(&["log", "-1", "--format=%an: %s", "annals"]);
    assert_eq!(
        String::from_utf8_lossy(&last.stdout).trim(),
        "Writer: many at once"
    );
}

#[tokio::test]
async fn a_git_store_keeps_to_a_branch_of_its_own() {
    let remote = GitRemote::new();
    remote.commit("README.md", "not a Store");
    let mirrors = remote.dir.path().join("m");
    let error = GitBackend::open(&remote.location(), &mirrors, true)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("#<branch>"), "{error}");
    let other =
        GitLocation::from_clone_url(remote.path().to_str().unwrap(), Some("memory")).unwrap();
    let absent = GitBackend::open(&other, &mirrors, false).await.unwrap();
    assert!(absent.is_none(), "a read-only open creates nothing");
    let store = GitBackend::open(&other, &mirrors, true)
        .await
        .unwrap()
        .unwrap();
    store.check_push().await.unwrap();

    // Once the branch holds anything else, its history is not annals's to drop.
    let remote = GitRemote::new();
    let store = remote.open().await;
    let (project, doc, rev) = (project(), DocId::generate(), RevId::generate());
    store
        .append(&project, &entry(1), &[(doc, rev, body("x"))])
        .await
        .unwrap();
    remote.commit("notes.txt", "mine");
    let error = store.erase_revision(&project, doc, rev).await.unwrap_err();
    assert!(error.to_string().contains("notes.txt"), "{error}");
    assert!(store.revision(&project, doc, rev).await.unwrap().is_some());
}

#[tokio::test]
async fn an_unreachable_git_store_says_so() {
    let remote = GitRemote::new();
    let store = remote.open().await;
    fs::remove_dir_all(remote.path()).unwrap();
    let error = store.entries_since(&project(), None, 1).await.unwrap_err();
    assert!(matches!(error, StoreError::Git(_)), "{error}");
    let error = store.append(&project(), &entry(1), &[]).await.unwrap_err();
    assert!(matches!(error, StoreError::Git(_)), "{error}");
}

macro_rules! on_every_backend {
    ($($name:ident),+ $(,)?) => {
        mod memory {
            $(
                #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
                async fn $name() {
                    super::$name(super::Fixture::memory()).await;
                }
            )+
        }
        mod folder {
            $(
                #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
                async fn $name() {
                    super::$name(super::Fixture::folder()).await;
                }
            )+
        }
        mod minio {
            $(
                #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
                #[ignore = "needs MinIO: run scripts/test-minio.sh"]
                async fn $name() {
                    super::$name(super::Fixture::minio()).await;
                }
            )+
        }
    };
}

on_every_backend!(
    marker_keeps_its_id,
    racing_creators_agree,
    newer_layout_is_read_only,
    append_and_read_back,
    concurrent_appends_have_one_winner,
    retrying_appends_stay_dense,
    checkpoints_are_sorted_and_create_only,
    current_view_puts_and_deletes,
    sweep_deletes_only_old_orphans,
    sweep_keeps_the_latest_three_checkpoints,
    erasing_deletes_one_revision_and_may_be_repeated,
    projects_are_found_by_their_logs_and_revisions,
    probe_succeeds,
);

#[tokio::test]
#[ignore = "needs MinIO: run scripts/test-minio.sh"]
async fn minio_refuses_wrong_credentials_and_read_only_opens_write_nothing() {
    let minio = Minio::new();
    let (location, settings) = (&minio.location, &minio.settings);
    let good = minio.credentials(Host::current());
    let absent = open_s3(location, settings, good.clone(), false)
        .await
        .unwrap();
    assert!(absent.is_none());
    let nothing: Vec<_> = futures::TryStreamExt::try_collect(minio.raw().list(None))
        .await
        .unwrap();
    assert!(nothing.is_empty());

    let created = minio.open().await;
    let found = open_s3(location, settings, good, false).await.unwrap();
    assert_eq!(found.unwrap().id(), created.id());

    let mut host = Host::current();
    host.vars.insert(
        "ANNALS_MINIO_SECRET_KEY".into(),
        "THISISAVERYLONGANDVERYOBVIOUSTESTWRONGSECRET".into(),
    );
    let error = open_s3(location, settings, minio.credentials(host), true)
        .await
        .unwrap_err();
    assert!(matches!(error, StoreError::AccessDenied(_)), "{error}");

    let mut host = Host::current();
    host.vars
        .remove(std::ffi::OsStr::new("ANNALS_MINIO_SECRET_KEY"));
    let error = open_s3(location, settings, minio.credentials(host), true)
        .await
        .unwrap_err();
    assert!(matches!(error, StoreError::Credentials(_)), "{error}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs MinIO: run scripts/test-minio.sh"]
async fn minio_takes_a_project_moved_from_a_folder() {
    let (folder, minio) = (Fixture::folder(), Fixture::minio());
    let source: Arc<dyn Store> = folder.open().await;
    let target: Arc<dyn Store> = minio.open().await;
    let open = |store: Arc<dyn Store>| async move {
        Project::open(store, project())
            .await
            .unwrap()
            .with_checkpoint_interval(std::num::NonZeroU64::MIN)
    };
    let writer = WriteContext {
        author: entry(1).envelope.author,
        repo: None,
    };
    let old = open(source.clone()).await;
    old.create(
        &writer,
        NewDocument {
            kind: Kind::Doc,
            slug: Slug::new("moved").unwrap(),
            title: "Moved".to_owned(),
            tags: Vec::new(),
            body: "THISISAVERYLONGANDVERYOBVIOUSTESTVALUE".to_owned(),
            adr_status: None,
            supersedes: None,
        },
    )
    .await
    .unwrap();
    let mut secret = None;
    for body in ["secret", "kept"] {
        let committed = old
            .append_journal(
                &writer,
                NewEntry {
                    journal: Some("journal/main".parse().unwrap()),
                    body: body.to_owned(),
                    ..NewEntry::default()
                },
            )
            .await
            .unwrap();
        secret.get_or_insert((
            committed.entry.change.doc().unwrap(),
            committed.entry.change.revision().unwrap(),
        ));
    }
    let (journal, secret) = secret.unwrap();
    old.erase(&writer, &DocRef::Id(journal), secret, None)
        .await
        .unwrap();

    let new = open(target.clone()).await;
    let handover = old.move_to(&writer, &new).await.unwrap();
    assert_eq!((handover.entries, handover.revisions), (4, 2));
    assert_eq!(
        target.entries_since(&project(), None, 10).await.unwrap(),
        source.entries_since(&project(), None, 4).await.unwrap()
    );
    assert!(
        target
            .revision(&project(), journal, secret)
            .await
            .unwrap()
            .is_none()
    );
    let view = format!("projects/{}/current/doc/moved.md", project());
    assert_eq!(minio.read(&view).await, folder.read(&view).await);

    assert!(old.move_to(&writer, &new).await.unwrap().resumed);
    let removed = old.remove_moved_content().await.unwrap();
    assert_eq!(removed.revisions, 2);
    assert!(folder.read(&view).await.is_none());
    assert!(matches!(old.sync().await, Err(ProjectError::Moved { .. })));

    // And the same in reverse, removing from the bucket.
    let back: Arc<dyn Store> = Fixture::folder().open().await;
    let third = open(back).await;
    new.move_to(&writer, &third).await.unwrap();
    assert_eq!(new.remove_moved_content().await.unwrap().revisions, 2);
    assert!(minio.read(&view).await.is_none());
    let read = third.read(&"doc/moved".parse().unwrap(), None, None).await;
    assert_eq!(read.unwrap().body, "THISISAVERYLONGANDVERYOBVIOUSTESTVALUE");
}

#[tokio::test]
async fn sweep_removes_old_staging_files() {
    let dir = tempfile::tempdir().unwrap();
    let store = ObjectBackend::open_folder(dir.path().to_path_buf())
        .await
        .unwrap();
    let project = ProjectId::new("demo").unwrap();
    store.append(&project, &entry(1), &[]).await.unwrap();

    let stage = |name: &str, age: Duration| {
        let path = dir.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        File::create(&path)
            .unwrap()
            .set_modified(SystemTime::now() - age)
            .unwrap();
        path
    };
    let old = [
        stage("annals.json#1", 2 * DAY),
        stage("projects/demo/log/00000000000000000002.json#1", 2 * DAY),
        stage("projects/demo/current/doc/a.md#12", 2 * DAY),
        stage("_probe/x#1", 2 * DAY),
    ];
    let kept = [
        stage(
            "projects/demo/log/00000000000000000003.json#1",
            Duration::ZERO,
        ),
        stage("projects/demo/current/doc/c#sharp.md", 2 * DAY),
        stage("someone-elses-file#1", 2 * DAY),
    ];

    let report = store
        .sweep(&project, &HashSet::new(), DAY, false)
        .await
        .unwrap();
    assert_eq!(report.staging_files.len(), old.len());
    assert!(old.iter().all(|path| !path.exists()));
    assert!(kept.iter().all(|path| path.exists()));
    assert!(store.entry(&project, Seq(1)).await.unwrap().is_some());
}

#[tokio::test]
async fn urls_open_stores() {
    let dir = tempfile::tempdir().unwrap();
    let relative = open_store("file://nested/.annals", Some(dir.path()))
        .await
        .unwrap();
    let root = dir.path().join("nested/.annals");
    assert!(root.join("annals.json").is_file());
    let absolute = open_store(&format!("file://{}", root.display()), None)
        .await
        .unwrap();
    assert_eq!(absolute.id(), relative.id());

    let memory = open_store("memory://", None).await.unwrap();
    assert_ne!(memory.id(), relative.id());

    for unsupported in [
        "s3://bucket/prefix",
        "git+ssh://host/repo",
        "annals+https://host",
    ] {
        let error = open_store(unsupported, None).await.unwrap_err();
        assert!(matches!(error, StoreError::Unsupported(_)), "{unsupported}");
    }
    for invalid in [
        "file://relative",
        "file://",
        "memory://x",
        "/a/path",
        "ftp://x",
    ] {
        let error = open_store(invalid, None).await.unwrap_err();
        assert!(matches!(error, StoreError::InvalidUrl { .. }), "{invalid}");
    }
}

#[tokio::test]
async fn corrupt_marker_is_reported() {
    let objects = Arc::new(InMemory::new());
    objects
        .put(&Path::from("annals.json"), "not json".into())
        .await
        .unwrap();
    let error = ObjectBackend::open(objects, "memory").await.unwrap_err();
    assert!(matches!(error, StoreError::Corrupt { .. }));
}

#[test]
fn project_ids_are_validated() {
    for good in ["annals", "github.com/huijiro/mcp-docs", "a/0_b.c"] {
        assert!(ProjectId::new(good).is_ok(), "{good}");
    }
    for bad in [
        "", "/a", "a/", "a//b", "..", "a/.b", "-a", "A", "a b", "a#1",
    ] {
        assert!(ProjectId::new(bad).is_err(), "{bad:?}");
    }
    assert!(serde_json::from_str::<ProjectId>("\"../x\"").is_err());
}

#[test]
fn seq_keys_are_zero_padded() {
    assert_eq!(Seq(42).key(), "00000000000000000042");
    assert_eq!(Seq(u64::MAX).key().len(), 20);
    assert_eq!(Seq::from_key("00000000000000000042"), Some(Seq(42)));
    assert_eq!(Seq::from_key("42"), None);
    assert_eq!(Seq::from_key("99999999999999999999"), None);
}

/// How a provider can misbehave on a create-only write.
#[derive(Debug, Clone, Copy)]
enum Fault {
    /// The write lands but the response is lost.
    ErrorAfterCommit,
    /// S3's 409: reports a conflict without writing anything.
    ConflictWithoutWrite,
    /// Create-only writes never work, as on a filesystem without hard links.
    CreateFails,
    /// The condition is silently dropped.
    ConditionIgnored,
}

#[derive(Debug, Default)]
struct FaultyStore {
    inner: InMemory,
    /// The fault, and how many more create-only writes it affects.
    armed: Mutex<Option<(Fault, u32)>>,
}

impl FaultyStore {
    fn arm(&self, fault: Fault, times: u32) {
        *self.armed.lock().unwrap() = Some((fault, times));
    }

    fn take(&self) -> Option<Fault> {
        let mut armed = self.armed.lock().unwrap();
        let (fault, times) = armed.as_mut()?;
        let fault = *fault;
        *times -= 1;
        if *times == 0 {
            *armed = None;
        }
        Some(fault)
    }
}

fn generic() -> object_store::Error {
    object_store::Error::Generic {
        store: "faulty",
        source: "injected failure".into(),
    }
}

impl fmt::Display for FaultyStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FaultyStore")
    }
}

#[async_trait]
impl ObjectStore for FaultyStore {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        mut opts: PutOptions,
    ) -> object_store::Result<PutResult> {
        let fault = match opts.mode {
            PutMode::Create => self.take(),
            _ => None,
        };
        match fault {
            None => self.inner.put_opts(location, payload, opts).await,
            Some(Fault::ErrorAfterCommit) => {
                self.inner.put_opts(location, payload, opts).await?;
                Err(generic())
            }
            Some(Fault::ConflictWithoutWrite) => Err(object_store::Error::AlreadyExists {
                path: location.to_string(),
                source: "injected conflict".into(),
            }),
            Some(Fault::CreateFails) => Err(generic()),
            Some(Fault::ConditionIgnored) => {
                opts.mode = PutMode::Overwrite;
                self.inner.put_opts(location, payload, opts).await
            }
        }
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        opts: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, opts).await
    }

    async fn get_opts(
        &self,
        location: &Path,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<Path>>,
    ) -> BoxStream<'static, object_store::Result<Path>> {
        self.inner.delete_stream(locations)
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &Path,
        to: &Path,
        options: CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

async fn faulty() -> (Arc<FaultyStore>, ObjectBackend) {
    let objects = Arc::new(FaultyStore::default());
    let store = ObjectBackend::open(objects.clone(), "faulty")
        .await
        .unwrap();
    (objects, store)
}

#[tokio::test]
async fn ambiguous_commit_is_recognised_by_write_id() {
    let (objects, store) = faulty().await;
    objects.arm(Fault::ErrorAfterCommit, 1);
    let outcome = store.append(&project(), &entry(1), &[]).await.unwrap();
    assert_eq!(outcome, AppendOutcome::Appended);

    objects.arm(Fault::ErrorAfterCommit, 1);
    let outcome = store.append(&project(), &entry(1), &[]).await.unwrap();
    assert_eq!(outcome, AppendOutcome::SeqTaken);
}

#[tokio::test]
async fn unwritten_conflict_is_retried_a_bounded_number_of_times() {
    let (objects, store) = faulty().await;
    objects.arm(Fault::ConflictWithoutWrite, 1);
    let outcome = store.append(&project(), &entry(1), &[]).await.unwrap();
    assert_eq!(outcome, AppendOutcome::Appended);
    assert!(store.entry(&project(), Seq(1)).await.unwrap().is_some());

    objects.arm(Fault::ConflictWithoutWrite, u32::MAX);
    let error = store.append(&project(), &entry(2), &[]).await.unwrap_err();
    assert!(matches!(error, StoreError::Unavailable { .. }), "{error}");

    objects.arm(Fault::ConflictWithoutWrite, 1);
    store
        .put_checkpoint(&project(), Seq(1), body("c"))
        .await
        .unwrap();
    assert!(
        store
            .checkpoint(&project(), Seq(1))
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn probe_rejects_providers_without_create_only_writes() {
    for fault in [Fault::ConditionIgnored, Fault::CreateFails] {
        let (objects, store) = faulty().await;
        objects.arm(fault, u32::MAX);
        let error = store.probe().await.unwrap_err();
        assert!(
            matches!(&error, StoreError::ConditionalWritesUnsupported { provider, .. } if provider == "faulty"),
            "{fault:?}: {error}"
        );
    }

    for fault in [Fault::ConditionIgnored, Fault::CreateFails] {
        let objects = Arc::new(FaultyStore::default());
        objects.arm(fault, u32::MAX);
        let error = ObjectBackend::open(objects.clone(), "faulty")
            .await
            .unwrap_err();
        assert!(
            matches!(error, StoreError::ConditionalWritesUnsupported { .. }),
            "{fault:?}: {error}"
        );
        // Nothing is left behind, so the bucket does not look like a Store.
        let left: Vec<_> = objects.list(None).try_collect().await.unwrap();
        assert!(left.is_empty(), "{fault:?}: {left:?}");
    }
}
