//! The operations layer against temporary repositories, In-repo Stores and the `ScanIndex`.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use annals_core::credentials::Host;
use annals_core::document::{AdrStatus, slugify};
use annals_core::index::{Index, ScanIndex};
use annals_core::ops::{
    BRIEF_LIMIT, Engine, EraseRequest, ExportRequest, IndexFactory, Markdown, Operation, OpsError,
    ReadResponse, SearchResponse, Settings, SweepRequest, UpgradeRequest, UpgradeStatus,
    WarningCode, WriteResponse,
};
use annals_core::reference::Staleness;
use annals_core::state::Rejection;
use annals_core::store::{ObjectBackend, Seq};
use common::GitRepo;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempfile::TempDir;
use ulid::Ulid;

const MISSING_ID: &str = "00000000000000000000000000";
const SECRET: &str = "THISISAVERYLONGANDVERYOBVIOUSTESTVALUE";

fn request<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

fn index() -> IndexFactory {
    Arc::new(|_, project| {
        let index: Arc<dyn Index> = Arc::new(ScanIndex::new(project));
        Box::pin(async move { Ok(index) })
    })
}

/// A repository, and a home for the User Config that is not the developer's.
struct World {
    git: GitRepo,
    home: TempDir,
}

impl World {
    fn new() -> Self {
        Self {
            git: GitRepo::new(),
            home: tempfile::tempdir().unwrap(),
        }
    }

    fn named(project: &str) -> Self {
        let world = Self::new();
        world.project_config(project);
        world
    }

    fn project_config(&self, project: &str) {
        self.git
            .write(".annals.toml", &format!("project = \"{project}\"\n"));
    }

    fn user_config(&self, text: &str) {
        fs::write(self.home.path().join("config.toml"), text).unwrap();
    }

    fn settings(&self, cwd: &Path) -> Settings {
        Settings {
            host: Arc::new(Host::current()),
            cwd: cwd.to_owned(),
            config_path: Some(self.home.path().join("config.toml")),
            read_only: false,
            index: index(),
            sync_interval: Duration::ZERO,
            sweep_stamps: Some(self.home.path().join("sweep")),
            seen: Some(self.home.path().join("seen")),
            mirrors: Some(self.home.path().join("git")),
            skill_version: None,
        }
    }

    fn engine(&self) -> Engine {
        Engine::new(self.settings(&self.git.path))
    }

    fn read_only(&self) -> Engine {
        Engine::new(Settings {
            read_only: true,
            ..self.settings(&self.git.path)
        })
    }

    fn store(&self) -> PathBuf {
        self.git.full(".annals")
    }
}

async fn create(engine: &Engine, value: Value) -> WriteResponse {
    engine.create(&[], request(value)).await.unwrap()
}

async fn doc(engine: &Engine, title: &str, body: &str) -> WriteResponse {
    create(engine, json!({"kind": "doc", "title": title, "body": body})).await
}

async fn adr(engine: &Engine, title: &str, body: &str) -> WriteResponse {
    create(engine, json!({"kind": "adr", "title": title, "body": body})).await
}

async fn append(engine: &Engine, body: &str) -> WriteResponse {
    engine
        .append_journal(&[], request(json!({"body": body})))
        .await
        .unwrap()
}

async fn read(engine: &Engine, document: &str) -> ReadResponse {
    engine
        .read(&[], request(json!({"document": document})))
        .await
        .unwrap()
}

async fn search(engine: &Engine, value: Value) -> SearchResponse {
    engine.search(&[], request(value)).await.unwrap()
}

fn found(response: &SearchResponse) -> Vec<&str> {
    let mut names: Vec<&str> = response
        .results
        .iter()
        .map(|row| row.document.as_str())
        .collect();
    names.sort_unstable();
    names
}

async fn project_of(engine: &Engine, roots: &[PathBuf], value: Value) -> String {
    let brief = engine.brief(roots, request(value)).await.unwrap();
    brief.meta.project.to_string()
}

fn codes(warnings: &[annals_core::ops::Warning]) -> Vec<WarningCode> {
    warnings.iter().map(|warning| warning.code).collect()
}

/// Every file under `dir`, with its content and modification time.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>, SystemTime)> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let modified = fs::metadata(&path).unwrap().modified().unwrap();
                files.push((path.clone(), fs::read(&path).unwrap(), modified));
            }
        }
    }
    files.sort();
    files
}

#[tokio::test]
async fn with_no_configuration_the_store_is_in_the_repository_and_ignores_itself() {
    let world = World::new();
    world.git.git(&["status", "--porcelain"]);
    let engine = world.engine();
    let written = doc(&engine, "First", "x").await;
    let directory = world.git.path.file_name().unwrap().to_str().unwrap();
    assert_eq!(
        written.meta.project.as_str(),
        slugify(directory).unwrap().as_str()
    );
    assert_eq!(
        written.meta.store.url,
        format!("file://{}", world.store().display())
    );
    assert_eq!(
        fs::read_to_string(world.store().join(".gitignore")).unwrap(),
        "*\n"
    );
    assert_eq!(world.git.git(&["status", "--porcelain"]), "");
    assert_eq!(written.meta.as_of, Some(Seq(1)));
}

#[tokio::test]
async fn the_project_comes_from_the_project_config_then_the_remote() {
    let world = World::new();
    world
        .git
        .git(&["remote", "add", "origin", "git@example.invalid:Me/Demo.git"]);
    let engine = world.engine();
    assert_eq!(
        project_of(&engine, &[], json!({})).await,
        "example.invalid/me/demo"
    );
    world.project_config("chosen");
    assert_eq!(project_of(&engine, &[], json!({})).await, "chosen");
}

#[tokio::test]
async fn the_repository_is_the_named_one_then_a_root_then_the_working_directory() {
    let world = World::named("from-cwd");
    let root = World::named("from-root");
    let named = World::named("from-argument");
    let nowhere = tempfile::tempdir().unwrap();
    let engine = world.engine();
    let roots = [nowhere.path().to_owned(), root.git.path.clone()];
    assert_eq!(project_of(&engine, &[], json!({})).await, "from-cwd");
    assert_eq!(project_of(&engine, &roots, json!({})).await, "from-root");
    // A directory inside the repository will do.
    let inside = json!({"repo_path": named.git.full("src")});
    assert_eq!(project_of(&engine, &roots, inside).await, "from-argument");
    // With no usable root, the working directory is left.
    assert_eq!(
        project_of(&engine, &roots[..1], json!({})).await,
        "from-cwd"
    );
    // A named path is never quietly replaced by another repository.
    let wrong = engine
        .brief(&roots, request(json!({"repo_path": nowhere.path()})))
        .await;
    assert!(
        matches!(wrong, Err(OpsError::NotARepository { .. })),
        "{wrong:?}"
    );
    let outside = Engine::new(world.settings(nowhere.path()));
    let lost = outside.brief(&[], request(json!({}))).await.unwrap_err();
    assert!(lost.to_string().contains("Pass repo_path"), "{lost}");
}

#[tokio::test]
async fn a_linked_worktree_shares_the_main_worktrees_store() {
    let world = World::new();
    let elsewhere = tempfile::tempdir().unwrap();
    let linked = elsewhere.path().join("linked-checkout");
    world.git.git(&[
        "worktree",
        "add",
        "--quiet",
        "-b",
        "side",
        linked.to_str().unwrap(),
    ]);
    let engine = world.engine();
    let from_linked = Engine::new(world.settings(&linked));
    let written = doc(&from_linked, "Shared", "x").await;
    let seen = read(&engine, "doc/shared").await;
    assert_eq!(seen.meta.project, written.meta.project);
    assert_eq!(seen.meta.store, written.meta.store);
    assert!(!linked.join(".annals").exists());
    assert_eq!(seen.envelope.branch.as_deref(), Some("side"));
}

#[tokio::test]
async fn a_shared_store_fails_loudly_when_nothing_names_the_project() {
    let world = World::new();
    let shared = tempfile::tempdir().unwrap();
    world.user_config(&format!(
        "default_store = \"shared\"\n[stores.shared]\nurl = \"file://{}\"\n",
        shared.path().display()
    ));
    let engine = world.engine();
    let error = engine.brief(&[], request(json!({}))).await.unwrap_err();
    assert!(
        matches!(error, OpsError::UnresolvedProject { .. }),
        "{error}"
    );
    assert!(error.to_string().contains("annals setup"), "{error}");
    assert!(!world.store().exists());

    world.project_config("demo");
    let written = doc(&engine, "A", "x").await;
    assert_eq!(
        written.meta.store.url,
        format!("file://{}", shared.path().display())
    );
    assert!(shared.path().join("projects/demo/log").is_dir());
    assert!(!shared.path().join(".gitignore").exists());
}

#[tokio::test]
async fn the_user_config_maps_projects_to_stores() {
    let world = World::named("demo");
    let shared = tempfile::tempdir().unwrap();
    world.user_config(&format!(
        "default_store = \"missing\"\n[stores.mine]\nurl = \"file://{}\"\n[projects]\ndemo = \
         \"mine\"\n",
        shared.path().display()
    ));
    let engine = world.engine();
    let written = doc(&engine, "A", "x").await;
    assert!(
        written
            .meta
            .store
            .url
            .ends_with(shared.path().to_str().unwrap())
    );

    // The config is read afresh, so edits apply at once.
    world.project_config("other");
    let error = engine.brief(&[], request(json!({}))).await.unwrap_err();
    assert!(
        matches!(&error, OpsError::UnknownStore { name } if name == "missing"),
        "{error}"
    );

    // The In-repo Store spelled out keeps its rules, naming by directory included.
    let spelled = World::new();
    spelled.user_config("default_store = \"here\"\n[stores.here]\nurl = \"file://.annals\"\n");
    doc(&spelled.engine(), "A", "x").await;
    assert!(spelled.store().join(".gitignore").is_file());

    world.user_config("default_store = [");
    let error = engine.brief(&[], request(json!({}))).await.unwrap_err();
    assert!(matches!(error, OpsError::Config(_)), "{error}");

    world.user_config("");
    world.git.write(".annals.toml", "project = \"Bad Id\"\n");
    let error = engine.brief(&[], request(json!({}))).await.unwrap_err();
    assert!(matches!(error, OpsError::Config(_)), "{error}");
}

#[tokio::test]
async fn an_unusable_store_is_an_error_not_an_empty_result() {
    let world = World::named("demo");
    let file = world.home.path().join("not-a-folder");
    fs::write(&file, "x").unwrap();
    world.user_config(&format!(
        "default_store = \"broken\"\n[stores.broken]\nurl = \"file://{}\"\n",
        file.display()
    ));
    let error = world
        .engine()
        .search(&[], request(json!({})))
        .await
        .unwrap_err();
    assert!(matches!(error, OpsError::Open { .. }), "{error}");
    world.user_config("default_store = \"s\"\n[stores.s]\nurl = \"s3://bucket\"\n");
    let error = world
        .engine()
        .search(&[], request(json!({})))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("annals store add"), "{error}");
}

#[tokio::test]
async fn every_operation_has_its_happy_path() {
    let world = World::named("demo");
    let engine = world.engine();

    let created = create(
        &engine,
        json!({"kind": "doc", "title": "Auth Flow", "tags": ["auth"],
               "body": "Tokens in [auth](repo:src/auth.rs).\n\n## Steps\n\nOld.\n"}),
    )
    .await;
    assert_eq!(created.document, "doc/auth-flow");
    assert_eq!(created.references[0].staleness, Staleness::Fresh);
    assert!(created.meta.warnings.is_empty(), "{:?}", created.meta);

    let revised = engine
        .revise(
            &[],
            request(json!({
                "document": "doc/auth-flow",
                "base_revision": created.current_revision,
                "edits": [
                    {"op": "replace", "find": "Tokens", "replace": "Sessions"},
                    {"op": "replace_section", "heading": "## Steps", "content": "New."},
                ],
                "slug": "sign-in",
            })),
        )
        .await
        .unwrap();
    assert_eq!(revised.document, "doc/sign-in");
    let now = read(&engine, "doc/auth-flow").await;
    assert_eq!(
        now.body,
        "Sessions in [auth](repo:src/auth.rs).\n\n## Steps\n\nNew.\n"
    );
    assert_eq!(now.current_revision, revised.current_revision);
    assert_eq!(now.aliases.len(), 1);
    assert_eq!(now.envelope.base_revision, Some(created.current_revision));
    let first = engine
        .read(
            &[],
            request(json!({"document": created.id, "revision": created.current_revision})),
        )
        .await
        .unwrap();
    assert!(first.body.starts_with("Tokens"));
    assert!(first.markdown().contains("(current is "));

    // Only the title: the body stays.
    let retitled = engine
        .revise(
            &[],
            request(
                json!({"document": created.id, "base_revision": revised.current_revision,
                           "title": "Signing in"}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(read(&engine, "doc/sign-in").await.body, now.body);
    let rewritten = engine
        .revise(
            &[],
            request(
                json!({"document": created.id, "base_revision": retitled.current_revision,
                           "body": "Sessions, see <repo:src/auth.rs>.\n"}),
            ),
        )
        .await
        .unwrap();

    adr(&engine, "Use MySQL", "Why.").await;
    let new = create(
        &engine,
        json!({"kind": "adr", "title": "Use Postgres", "body": "Because.",
               "supersedes": "adr/use-mysql"}),
    )
    .await;
    assert_eq!(new.status, Some(AdrStatus::Proposed));
    let accepted = engine
        .set_adr_status(
            &[],
            request(
                json!({"document": "adr/use-postgres", "base_revision": new.current_revision,
                           "status": "accepted"}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(accepted.status, Some(AdrStatus::Accepted));
    assert_eq!(accepted.revision, None);
    assert_eq!(read(&engine, "adr/use-mysql").await.superseded_by, [new.id]);

    let entry = append(&engine, "# Started auth\n\nDetails.").await;
    assert_eq!(entry.document, "journal/main");
    let topic = engine
        .append_journal(
            &[],
            request(json!({"journal": "release", "body": "Cut.", "tags": ["ops"]})),
        )
        .await
        .unwrap();
    assert_eq!(topic.document, "journal/release");
    let correction = engine
        .append_journal(
            &[],
            request(json!({"body": "Actually finished auth.", "corrects": entry.current_revision})),
        )
        .await
        .unwrap();
    assert_eq!(correction.id, entry.id);

    // Search and its filters.
    let all = search(&engine, json!({})).await;
    assert_eq!(
        found(&all),
        [
            "adr/use-postgres",
            "doc/sign-in",
            "journal/main",
            "journal/main",
            "journal/release"
        ]
    );
    assert_eq!(all.meta.as_of, Some(correction.committed));
    let with_superseded = search(
        &engine,
        json!({"kinds": ["adr"], "include_superseded": true}),
    )
    .await;
    assert_eq!(
        found(&with_superseded),
        ["adr/use-mysql", "adr/use-postgres"]
    );
    assert_eq!(
        found(&search(&engine, json!({"statuses": ["accepted"]})).await),
        ["adr/use-postgres"]
    );
    assert_eq!(
        found(&search(&engine, json!({"tags": ["ops"]})).await),
        ["journal/release"]
    );
    assert_eq!(
        found(&search(&engine, json!({"query": "FINISHED auth"})).await),
        ["journal/main"]
    );
    assert_eq!(
        found(&search(&engine, json!({"branch": "main", "query": "cut"})).await),
        ["journal/release"]
    );
    for path in ["src/auth.rs", "./src/auth.rs", "repo:src/auth.rs#L1"] {
        assert_eq!(
            found(&search(&engine, json!({"references_path": path})).await),
            ["doc/sign-in"],
            "{path}"
        );
    }
    let absolute = json!({"references_path": world.git.full("src/auth.rs")});
    assert_eq!(found(&search(&engine, absolute).await), ["doc/sign-in"]);
    assert!(
        search(&engine, json!({"until": "2000-01-01"}))
            .await
            .results
            .is_empty()
    );
    assert_eq!(
        search(&engine, json!({"since": "2000-01-01T00:00:00Z"}))
            .await
            .results
            .len(),
        5
    );
    let page = search(&engine, json!({"limit": 3})).await;
    assert_eq!(page.results.len(), 3);
    let rest = search(&engine, json!({"limit": 3, "cursor": page.next_cursor})).await;
    assert_eq!((rest.results.len(), rest.next_cursor.clone()), (2, None));
    assert!(
        search(&engine, json!({"query": "nothing-says-this"}))
            .await
            .markdown()
            .contains("Nothing found")
    );

    let removed = engine
        .remove(
            &[],
            request(
                json!({"document": "doc/sign-in", "base_revision": rewritten.current_revision,
                           "reason": "obsolete"}),
            ),
        )
        .await
        .unwrap();
    assert!(removed.removed);
    assert!(
        search(&engine, json!({"kinds": ["doc"]}))
            .await
            .results
            .is_empty()
    );
    assert_eq!(
        found(&search(&engine, json!({"kinds": ["doc"], "include_removed": true})).await),
        ["doc/sign-in"]
    );
    let hidden = engine
        .read(&[], request(json!({"document": "doc/sign-in"})))
        .await
        .unwrap_err();
    assert!(
        matches!(&hidden, OpsError::Removed { reason, .. } if reason == "obsolete"),
        "{hidden}"
    );
    let shown = engine
        .read(
            &[],
            request(json!({"document": "doc/sign-in", "include_removed": true})),
        )
        .await
        .unwrap();
    assert_eq!(shown.removed.as_deref(), Some("obsolete"));
    let restored = engine
        .restore(&[], request(json!({"document": "doc/sign-in"})))
        .await
        .unwrap();
    assert!(!restored.removed);

    let history = engine
        .history(&[], request(json!({"document": "doc/sign-in"})))
        .await
        .unwrap();
    let operations: Vec<Operation> = history.changes.iter().map(|c| c.operation).collect();
    assert_eq!(
        operations,
        [
            Operation::Restore,
            Operation::Remove,
            Operation::Revise,
            Operation::Revise,
            Operation::Revise,
            Operation::Create
        ]
    );
    assert_eq!(history.changes[0].envelope.author.name, "Test");
    let newest = engine
        .history(&[], request(json!({"document": created.id, "limit": 4})))
        .await
        .unwrap();
    let older = engine
        .history(
            &[],
            request(json!({"document": created.id, "limit": 4, "cursor": newest.next_cursor})),
        )
        .await
        .unwrap();
    assert_eq!((older.changes.len(), older.next_cursor.clone()), (2, None));

    let brief = engine.brief(&[], request(json!({}))).await.unwrap();
    assert_eq!(brief.branch.as_deref(), Some("main"));
    assert_eq!(
        (brief.counts.docs, brief.counts.adrs, brief.counts.journals),
        (1, 2, 2)
    );
    for expected in [
        "# Brief: demo",
        "## Recent in journal/main",
        "Actually finished auth.",
        "Started auth",
        "## Accepted ADRs",
        "adr/use-postgres: Use Postgres",
        "1 proposed, 1 accepted",
    ] {
        assert!(
            brief.brief.contains(expected),
            "{expected}\n{}",
            brief.brief
        );
    }
    // A Brief lists Documents rather than including their text.
    assert!(!brief.brief.contains("Because."));
    // A superseded ADR is not listed.
    assert!(!brief.brief.contains("use-mysql"));
}

#[tokio::test]
async fn every_failure_says_what_to_do_next() {
    let world = World::named("demo");
    let engine = world.engine();
    let empty = engine.brief(&[], request(json!({}))).await.unwrap();
    assert_eq!(empty.meta.as_of, None);
    assert!(empty.brief.contains("No Documents yet"), "{}", empty.brief);

    let created = doc(&engine, "A", "one one").await;
    let base = created.current_revision;
    let revised = engine
        .revise(
            &[],
            request(json!({"document": "doc/a", "base_revision": base, "body": "two"})),
        )
        .await
        .unwrap();
    let current = revised.current_revision;

    // A stale base is a conflict naming the current Revision, even when the edit would not
    // match any more either.
    for change in [
        json!({"body": "three"}),
        json!({"edits": [{"op": "replace", "find": "one", "replace": "x"}]}),
    ] {
        let mut value = json!({"document": "doc/a", "base_revision": base});
        value
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        let error = engine.revise(&[], request(value)).await.unwrap_err();
        assert!(
            matches!(&error, OpsError::Conflict { current: now, .. } if *now == current),
            "{error}"
        );
        let message = error.to_string();
        assert!(
            message.contains("doc/a") && message.contains(&current.to_string()),
            "{message}"
        );
        assert!(message.contains("Read it"), "{message}");
    }
    let stale_remove = engine
        .remove(
            &[],
            request(json!({"document": "doc/a", "base_revision": base, "reason": "x"})),
        )
        .await
        .unwrap_err();
    assert!(matches!(stale_remove, OpsError::Conflict { .. }));

    let mismatch = engine
        .revise(
            &[],
            request(
                json!({"document": "doc/a", "base_revision": current, "edits": [
                    {"op": "replace", "find": "two", "replace": "2"},
                    {"op": "replace", "find": "2", "replace": "x", "expected_count": 5},
                ]}),
            ),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            mismatch,
            OpsError::EditCount {
                number: 2,
                expected: 5,
                found: 1,
                ..
            }
        ),
        "{mismatch}"
    );
    assert_eq!(read(&engine, "doc/a").await.body, "two");
    let no_heading = engine
        .revise(
            &[],
            request(
                json!({"document": "doc/a", "base_revision": current, "edits": [
                {"op": "replace_section", "heading": "Nope", "content": "x"}]}),
            ),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(no_heading, OpsError::Section { .. }),
        "{no_heading}"
    );

    for (value, says) in [
        (
            json!({"document": "doc/a", "base_revision": current}),
            "nothing to change",
        ),
        (
            json!({"document": "doc/a", "base_revision": current, "body": "x",
                   "edits": [{"op": "replace", "find": "a", "replace": "b"}]}),
            "not both",
        ),
        (
            json!({"document": "doc/a", "base_revision": "latest", "body": "x"}),
            "current_revision",
        ),
        (
            json!({"document": "nonsense", "base_revision": current, "body": "x"}),
            "kind/slug",
        ),
        (
            json!({"document": "doc/zzz", "base_revision": current, "body": "x"}),
            "Search for it",
        ),
        (
            json!({"document": MISSING_ID, "base_revision": current, "body": "x"}),
            "Search for it",
        ),
    ] {
        let error = engine.revise(&[], request(value)).await.unwrap_err();
        assert!(error.to_string().contains(says), "{says}: {error}");
    }

    let taken = engine
        .create(
            &[],
            request(json!({"kind": "doc", "title": "A", "body": ""})),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(taken, OpsError::Rejected(Rejection::SlugTaken { .. })),
        "{taken}"
    );
    assert!(taken.to_string().contains("Choose another Slug"));
    for (value, says) in [
        (
            json!({"kind": "journal", "title": "J", "body": ""}),
            "append",
        ),
        (
            json!({"kind": "doc", "title": "日本", "body": ""}),
            "Give a slug",
        ),
        (
            json!({"kind": "doc", "title": "B", "slug": "No", "body": ""}),
            "not a Slug",
        ),
        (
            json!({"kind": "doc", "title": "B", "body": "[x](repo:../up)"}),
            "repo:src/lib.rs",
        ),
    ] {
        let error = engine.create(&[], request(value)).await.unwrap_err();
        assert!(error.to_string().contains(says), "{says}: {error}");
    }

    let record = adr(&engine, "Decide", "x").await;
    let status = |status: &str, base: &annals_core::store::RevId| {
        request(json!({"document": "adr/decide", "base_revision": base, "status": status}))
    };
    let skipped = engine
        .set_adr_status(&[], status("deprecated", &record.current_revision))
        .await
        .unwrap_err();
    assert!(
        matches!(
            skipped,
            OpsError::Rejected(Rejection::InvalidTransition { .. })
        ),
        "{skipped}"
    );
    engine
        .set_adr_status(&[], status("accepted", &record.current_revision))
        .await
        .unwrap();
    let frozen = engine
        .revise(
            &[],
            request(
                json!({"document": "adr/decide", "base_revision": record.current_revision,
                           "edits": [{"op": "replace", "find": "absent", "replace": "y"}]}),
            ),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(frozen, OpsError::Rejected(Rejection::Frozen { .. })),
        "{frozen}"
    );

    let blank = engine
        .append_journal(&[], request(json!({"body": " \n"})))
        .await
        .unwrap_err();
    assert!(blank.to_string().contains("blank"));
    world.git.git(&["checkout", "--quiet", "--detach"]);
    let detached = engine
        .append_journal(&[], request(json!({"body": "x"})))
        .await
        .unwrap_err();
    assert!(
        detached.to_string().contains("Name a journal"),
        "{detached}"
    );

    let not_removed = engine
        .restore(&[], request(json!({"document": "doc/a"})))
        .await
        .unwrap_err();
    assert!(not_removed.to_string().contains("nothing to restore"));
    for (value, says) in [
        (json!({"limit": 0}), "out of range"),
        (json!({"limit": 101}), "out of range"),
        (json!({"cursor": "x"}), "not a cursor"),
        (json!({"since": "yesterday"}), "2026-12-05"),
        (json!({"references_path": "../up"}), "relative"),
    ] {
        let error = engine.search(&[], request(value)).await.unwrap_err();
        assert!(error.to_string().contains(says), "{says}: {error}");
    }
    let unknown = engine
        .read(
            &[],
            request(json!({"document": "doc/a", "revision": MISSING_ID})),
        )
        .await
        .unwrap_err();
    assert!(matches!(unknown, OpsError::NotFound { .. }), "{unknown}");
    for (document, says) in [("doc/zzz", "was not found"), ("x", "kind/slug")] {
        let error = engine
            .history(&[], request(json!({"document": document})))
            .await
            .unwrap_err();
        assert!(error.to_string().contains(says), "{error}");
    }
}

#[tokio::test]
async fn several_removed_documents_with_one_slug_must_be_named_by_id() {
    let world = World::named("demo");
    let engine = world.engine();
    let mut ids = Vec::new();
    for _ in 0..2 {
        let written = doc(&engine, "Twice", "x").await;
        engine
            .remove(
                &[],
                request(
                    json!({"document": written.id, "base_revision": written.current_revision,
                               "reason": "again"}),
                ),
            )
            .await
            .unwrap();
        ids.push(written.id);
    }
    let error = engine
        .restore(&[], request(json!({"document": "doc/twice"})))
        .await
        .unwrap_err();
    assert!(matches!(error, OpsError::Ambiguous { .. }), "{error}");
    engine
        .restore(&[], request(json!({"document": ids[0]})))
        .await
        .unwrap();
    // The live Document now answers to the Slug.
    assert_eq!(read(&engine, "doc/twice").await.id, ids[0]);
    let moved = engine
        .restore(&[], request(json!({"document": ids[1]})))
        .await
        .unwrap_err();
    assert!(matches!(
        moved,
        OpsError::Rejected(Rejection::RestoreSlugTaken { .. })
    ));
    engine
        .restore(&[], request(json!({"document": ids[1], "slug": "thrice"})))
        .await
        .unwrap();
}

#[tokio::test]
async fn staleness_is_reported_once_a_referenced_file_changes() {
    let world = World::named("demo");
    let engine = world.engine();
    let watching = doc(&engine, "Watching", "<repo:src/auth.rs>").await;
    doc(&engine, "Steady", "<repo:src/nested/mod.rs>").await;
    doc(&engine, "Plain", "no references").await;
    let fresh = search(&engine, json!({"stale_only": true})).await;
    assert!(fresh.results.is_empty() && fresh.meta.warnings.is_empty());

    world.git.write("src/auth.rs", "changed\n");
    let shown = read(&engine, "doc/watching").await;
    assert_eq!(shown.references[0].staleness, Staleness::Changed);
    assert_eq!(codes(&shown.meta.warnings), [WarningCode::Stale]);
    assert!(shown.markdown().contains("src/auth.rs changed"));

    let stale = search(&engine, json!({"stale_only": true})).await;
    assert_eq!(found(&stale), ["doc/watching"]);
    assert_eq!(stale.results[0].staleness.changed, 1);
    assert_eq!(codes(&stale.meta.warnings), [WarningCode::Stale]);
    let all = search(&engine, json!({})).await;
    let steady = all
        .results
        .iter()
        .find(|r| r.document == "doc/steady")
        .unwrap();
    assert_eq!((steady.staleness.fresh, steady.staleness.changed), (1, 0));

    let brief = engine.brief(&[], request(json!({}))).await.unwrap();
    assert_eq!(brief.counts.stale, 1);
    assert!(
        brief.brief.contains("- doc/watching: src/auth.rs changed"),
        "{}",
        brief.brief
    );
    assert_eq!(codes(&brief.meta.warnings), [WarningCode::Stale]);
    let history = engine
        .history(&[], request(json!({"document": "doc/watching"})))
        .await
        .unwrap();
    assert_eq!(codes(&history.meta.warnings), [WarningCode::Stale]);

    let repinned = engine
        .repin(
            &[],
            request(
                json!({"document": "doc/watching", "base_revision": watching.current_revision}),
            ),
        )
        .await
        .unwrap();
    assert!(repinned.meta.warnings.is_empty(), "{:?}", repinned.meta);
    assert!(
        search(&engine, json!({"stale_only": true}))
            .await
            .results
            .is_empty()
    );

    fs::remove_file(world.git.full("src/auth.rs")).unwrap();
    let gone = read(&engine, "doc/watching").await;
    assert_eq!(gone.references[0].staleness, Staleness::Missing);
    // A reference to nothing is said so as soon as it is written.
    let dangling = doc(&engine, "Dangling", "<repo:nowhere.rs>").await;
    assert_eq!(codes(&dangling.meta.warnings), [WarningCode::Stale]);
}

#[tokio::test]
async fn journal_entries_are_never_reported_stale() {
    let world = World::named("demo");
    let engine = world.engine();
    let entry = append(&engine, "Touched <repo:src/auth.rs>").await;
    let journal = entry.document.clone();
    world.git.write("src/auth.rs", "changed\n");

    // The Pin is still judged, so a reader can see the drift...
    let shown = read(&engine, &journal).await;
    assert_eq!(shown.references[0].staleness, Staleness::Changed);
    // ...but nothing warns about it, since a Journal Entry cannot be re-pinned.
    assert!(shown.meta.warnings.is_empty(), "{:?}", shown.meta);
    assert!(
        search(&engine, json!({"stale_only": true}))
            .await
            .results
            .is_empty()
    );
    let brief = engine.brief(&[], request(json!({}))).await.unwrap();
    assert_eq!(brief.counts.stale, 0);
    assert!(brief.meta.warnings.is_empty(), "{:?}", brief.meta);
    let next = append(&engine, "Again <repo:src/auth.rs>").await;
    assert!(next.meta.warnings.is_empty(), "{:?}", next.meta);
}

#[tokio::test]
async fn removed_documents_are_never_reported_stale() {
    let world = World::named("demo");
    let engine = world.engine();
    let written = doc(&engine, "Gone", "<repo:src/auth.rs>").await;
    world.git.write("src/auth.rs", "changed\n");

    let removed = engine
        .remove(
            &[],
            request(
                json!({"document": "doc/gone", "base_revision": written.current_revision,
                           "reason": "obsolete"}),
            ),
        )
        .await
        .unwrap();
    assert!(removed.meta.warnings.is_empty(), "{:?}", removed.meta);
    assert_eq!(removed.references[0].staleness, Staleness::Changed);

    let shown = engine
        .read(
            &[],
            request(json!({"document": "doc/gone", "include_removed": true})),
        )
        .await
        .unwrap();
    assert!(shown.meta.warnings.is_empty(), "{:?}", shown.meta);
    let found = search(&engine, json!({"query": "gone", "include_removed": true})).await;
    assert!(found.meta.warnings.is_empty(), "{:?}", found.meta);
    let history = engine
        .history(&[], request(json!({"document": "doc/gone"})))
        .await
        .unwrap();
    assert!(history.meta.warnings.is_empty(), "{:?}", history.meta);

    // Once restored it can be revised again, so the warning comes back.
    let restored = engine
        .restore(&[], request(json!({"document": "doc/gone"})))
        .await
        .unwrap();
    assert_eq!(codes(&restored.meta.warnings), [WarningCode::Stale]);
}

#[tokio::test]
async fn a_brief_stays_within_its_limit() {
    let world = World::named("demo");
    let engine = world.engine();
    for n in 0..30 {
        let title = format!("Decision number {n} {}", "with a long title ".repeat(8));
        let written = create(
            &engine,
            json!({"kind": "adr", "slug": format!("d{n}"), "title": title,
                   "body": "<repo:src/auth.rs>", "status": "accepted"}),
        )
        .await;
        assert_eq!(written.status, Some(AdrStatus::Accepted));
        append(&engine, &format!("Step {n} {}", "and more ".repeat(100))).await;
    }
    world.git.write("src/auth.rs", "changed\n");
    let brief = engine.brief(&[], request(json!({}))).await.unwrap();
    assert!(brief.brief.len() <= BRIEF_LIMIT, "{}", brief.brief.len());
    for expected in [
        "Step 29",
        "adr/d29",
        "## Stale references",
        "more: `search`",
    ] {
        assert!(
            brief.brief.contains(expected),
            "{expected}\n{}",
            brief.brief
        );
    }
    assert_eq!((brief.counts.adrs, brief.counts.stale), (30, 30));
    assert_eq!(brief.meta.warnings.len(), 1);
}

#[tokio::test]
async fn a_read_only_engine_never_writes_to_a_store() {
    let world = World::named("demo");
    let missing = world.read_only().brief(&[], request(json!({}))).await;
    assert!(
        matches!(missing, Err(OpsError::StoreMissing { .. })),
        "{missing:?}"
    );
    assert!(!world.store().exists());

    doc(&world.engine(), "A", "findable").await;
    fs::remove_file(world.store().join(".gitignore")).unwrap();
    let before = snapshot(&world.store());
    let engine = world.read_only();
    assert_eq!(
        found(&search(&engine, json!({"query": "findable"})).await),
        ["doc/a"]
    );
    read(&engine, "doc/a").await;
    engine.brief(&[], request(json!({}))).await.unwrap();
    engine
        .history(&[], request(json!({"document": "doc/a"})))
        .await
        .unwrap();
    engine.resources(&[]).await.unwrap();
    let refused = engine
        .append_journal(&[], request(json!({"body": "x"})))
        .await
        .unwrap_err();
    assert!(matches!(refused, OpsError::ReadOnly), "{refused}");
    assert_eq!(snapshot(&world.store()), before);
}

#[tokio::test]
async fn a_halted_log_is_read_with_a_warning_and_not_written() {
    let world = World::named("demo");
    doc(&world.engine(), "A", "before").await;
    doc(&world.engine(), "B", "after").await;
    let entry = world
        .store()
        .join(format!("projects/demo/log/{}.json", Seq(2).key()));
    let mut value: Value = serde_json::from_slice(&fs::read(&entry).unwrap()).unwrap();
    value["format"] = json!(2);
    fs::write(&entry, value.to_string()).unwrap();

    let engine = world.engine();
    let seen = search(&engine, json!({})).await;
    assert_eq!(found(&seen), ["doc/a"]);
    assert_eq!(seen.meta.as_of, Some(Seq(1)));
    assert_eq!(codes(&seen.meta.warnings), [WarningCode::Halted]);
    assert!(seen.markdown().contains("upgrade annals"));
    let shown = read(&engine, "doc/a").await;
    assert_eq!(codes(&shown.meta.warnings), [WarningCode::Halted]);
    let brief = engine.brief(&[], request(json!({}))).await.unwrap();
    assert_eq!(codes(&brief.meta.warnings), [WarningCode::Halted]);
    for error in [
        engine
            .create(
                &[],
                request(json!({"kind": "doc", "title": "C", "body": ""})),
            )
            .await
            .unwrap_err(),
        engine
            .revise(
                &[],
                request(json!({"document": "doc/a", "base_revision": shown.revision,
                               "body": "x"})),
            )
            .await
            .unwrap_err(),
    ] {
        assert!(matches!(error, OpsError::Halted(_)), "{error}");
        assert!(error.to_string().contains("Upgrade annals"), "{error}");
    }
}

#[tokio::test]
async fn catching_up_is_throttled_but_never_hides_a_document() {
    let world = World::named("demo");
    let slow = Engine::new(Settings {
        sync_interval: Duration::from_secs(3600),
        ..world.settings(&world.git.path)
    });
    assert!(search(&slow, json!({})).await.results.is_empty());
    let other = world.engine();
    let written = doc(&other, "Elsewhere", "x").await;
    assert!(search(&slow, json!({})).await.results.is_empty());
    // Asking for it by name looks again.
    assert_eq!(read(&slow, "doc/elsewhere").await.id, written.id);
    assert_eq!(found(&search(&slow, json!({})).await), ["doc/elsewhere"]);
    // The engine's own commits show at once.
    doc(&slow, "Mine", "x").await;
    assert_eq!(search(&slow, json!({})).await.results.len(), 2);
}

#[tokio::test]
async fn a_conflict_is_followed_by_a_read_that_sees_the_winner() {
    let world = World::named("demo");
    let slow = Engine::new(Settings {
        sync_interval: Duration::from_secs(3600),
        ..world.settings(&world.git.path)
    });
    let written = doc(&slow, "A", "one").await;
    let winner = world
        .engine()
        .revise(
            &[],
            request(
                json!({"document": "doc/a", "base_revision": written.current_revision,
                           "body": "theirs"}),
            ),
        )
        .await
        .unwrap();
    let lost = slow
        .remove(
            &[],
            request(
                json!({"document": "doc/a", "base_revision": written.current_revision,
                           "reason": "mine"}),
            ),
        )
        .await;
    assert!(matches!(lost, Err(OpsError::Conflict { .. })), "{lost:?}");
    assert_eq!(read(&slow, "doc/a").await.revision, winner.current_revision);
}

const DAYS: Duration = Duration::from_secs(48 * 60 * 60);

fn age(path: &Path, by: Duration) {
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(SystemTime::now() - by)
        .unwrap();
}

/// A file in the Store as a crashed writer leaves one, last touched `old` ago.
fn left_behind(world: &World, name: &str, old: Duration) -> PathBuf {
    let path = world.store().join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "x").unwrap();
    age(&path, old);
    path
}

fn orphan(world: &World, old: Duration) -> PathBuf {
    let name = format!(
        "projects/demo/revisions/{}/{}.md",
        Ulid::generate(),
        Ulid::generate()
    );
    left_behind(world, &name, old)
}

/// The files below a directory of the Store.
fn files(world: &World, below: &str) -> Vec<PathBuf> {
    let dir = world.store().join(below);
    if !dir.exists() {
        return Vec::new();
    }
    snapshot(&dir).into_iter().map(|(path, ..)| path).collect()
}

fn revision_file(world: &World, written: &WriteResponse, revision: impl ToString) -> PathBuf {
    world.store().join(format!(
        "projects/demo/revisions/{}/{}.md",
        written.id,
        revision.to_string()
    ))
}

fn stamp(world: &World) -> PathBuf {
    let mut stamps = fs::read_dir(world.home.path().join("sweep")).unwrap();
    stamps.next().unwrap().unwrap().path()
}

#[tokio::test]
async fn opening_a_store_sweeps_it_at_most_once_a_day() {
    let world = World::named("demo");
    let written = doc(&world.engine(), "A", "x").await;
    let committed = revision_file(&world, &written, written.current_revision);
    age(&committed, DAYS);
    let leftover = left_behind(&world, "projects/demo/log/leftover.json#1", DAYS);
    let unused = orphan(&world, DAYS);

    // The first engine swept moments ago.
    read(&world.engine(), "doc/a").await;
    assert!(leftover.exists() && unused.exists());

    age(&stamp(&world), DAYS);
    let recent = left_behind(&world, "projects/demo/log/recent.json#2", Duration::ZERO);
    let young = orphan(&world, Duration::from_secs(60 * 60));
    let shown = read(&world.engine(), "doc/a").await;
    assert!(shown.meta.warnings.is_empty(), "{:?}", shown.meta.warnings);
    assert!(!leftover.exists() && !unused.exists());
    assert!(recent.exists() && young.exists() && committed.exists());

    // Sweeping noted the time again.
    let again = orphan(&world, DAYS);
    read(&world.engine(), "doc/a").await;
    assert!(again.exists());
}

#[tokio::test]
async fn a_sweep_covers_every_project_keeps_what_the_log_names_and_can_just_look() {
    let world = World::named("demo");
    let engine = world.engine();
    let first = doc(&engine, "A", "one").await;
    let second = engine
        .revise(
            &[],
            request(
                json!({"document": "doc/a", "base_revision": first.current_revision,
                           "body": "two"}),
            ),
        )
        .await
        .unwrap();
    let gone = doc(&engine, "Gone", "removed, but kept").await;
    engine
        .remove(
            &[],
            request(
                json!({"document": "doc/gone", "base_revision": gone.current_revision,
                           "reason": "old"}),
            ),
        )
        .await
        .unwrap();
    world.project_config("other");
    let elsewhere = doc(&engine, "B", "x").await;
    world.project_config("demo");

    let named = [
        revision_file(&world, &first, first.current_revision),
        revision_file(&world, &first, second.current_revision),
        revision_file(&world, &gone, gone.current_revision),
        world.store().join(format!(
            "projects/other/revisions/{}/{}.md",
            elsewhere.id, elsewhere.current_revision
        )),
    ];
    named.iter().for_each(|path| age(path, DAYS));
    let unused = orphan(&world, DAYS);
    let young = orphan(&world, Duration::ZERO);
    let leftover = left_behind(&world, "annals.json#7", DAYS);
    // A Project whose first write never committed has no log at all.
    let stranded = left_behind(
        &world,
        &format!(
            "projects/never/revisions/{}/{}.md",
            Ulid::generate(),
            Ulid::generate()
        ),
        DAYS,
    );
    for seq in 1..=5 {
        left_behind(
            &world,
            &format!("projects/demo/checkpoints/{}.json.zst", Seq(seq).key()),
            Duration::ZERO,
        );
    }

    let before = snapshot(&world.store());
    let planned = engine
        .sweep_store(SweepRequest {
            dry_run: true,
            ..SweepRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(snapshot(&world.store()), before);
    let done = engine.sweep_store(SweepRequest::default()).await.unwrap();
    assert!(done.warnings.is_empty(), "{:?}", done.warnings);
    assert_eq!(
        serde_json::to_value(&planned.projects).unwrap(),
        serde_json::to_value(&done.projects).unwrap()
    );
    assert_eq!(planned.staging_files, ["annals.json#7"]);
    assert_eq!(done.staging_files, planned.staging_files);
    let projects: Vec<(&str, usize, Vec<Seq>)> = done
        .projects
        .iter()
        .map(|p| (p.project.as_str(), p.revisions.len(), p.checkpoints.clone()))
        .collect();
    assert_eq!(
        projects,
        [
            ("demo", 1, vec![Seq(1), Seq(2)]),
            ("never", 1, vec![]),
            ("other", 0, vec![]),
        ]
    );
    assert!(!unused.exists() && !leftover.exists() && !stranded.exists());
    assert!(young.exists());
    assert!(named.iter().all(|path| path.exists()));
    assert_eq!(files(&world, "projects/demo/checkpoints").len(), 3);

    let read_only = world
        .read_only()
        .sweep_store(SweepRequest::default())
        .await
        .unwrap_err();
    assert!(matches!(read_only, OpsError::ReadOnly), "{read_only}");
}

#[tokio::test]
async fn a_sweep_names_a_store_of_the_user_config_and_never_creates_one() {
    let world = World::named("demo");
    let shared = world.home.path().join("shared");
    world.user_config(&format!(
        "[stores.shared]\nurl = \"file://{}\"\n",
        shared.display()
    ));
    let engine = world.engine();
    let named = || SweepRequest {
        store: Some("shared".to_owned()),
        ..SweepRequest::default()
    };
    let missing = engine.sweep_store(named()).await.unwrap_err();
    assert!(
        matches!(missing, OpsError::StoreMissing { .. }),
        "{missing}"
    );
    assert!(!shared.exists());
    let unknown = engine
        .sweep_store(SweepRequest {
            store: Some("nowhere".to_owned()),
            ..SweepRequest::default()
        })
        .await
        .unwrap_err();
    assert!(
        matches!(unknown, OpsError::UnknownStore { .. }),
        "{unknown}"
    );

    ObjectBackend::open_folder(shared.clone()).await.unwrap();
    let swept = engine.sweep_store(named()).await.unwrap();
    assert_eq!(swept.store.url, format!("file://{}", shared.display()));
    assert!(swept.projects.is_empty());
}

#[tokio::test]
async fn a_halted_project_is_not_swept() {
    let world = World::named("demo");
    doc(&world.engine(), "A", "x").await;
    let log = world.store().join("projects/demo/log");
    fs::write(
        log.join(format!("{}.json", Seq(2).key())),
        r#"{"format":99}"#,
    )
    .unwrap();
    let unused = orphan(&world, DAYS);
    let swept = world
        .engine()
        .sweep_store(SweepRequest::default())
        .await
        .unwrap();
    assert!(swept.projects[0].skipped.is_some());
    assert_eq!(codes(&swept.warnings), [WarningCode::SweepFailed]);
    assert!(unused.exists());
}

#[tokio::test]
async fn an_upgrade_reports_the_layout_and_changes_nothing() {
    let world = World::named("demo");
    doc(&world.engine(), "A", "x").await;
    let before = snapshot(&world.store());

    let current = world
        .read_only()
        .upgrade_store(UpgradeRequest::default())
        .await
        .unwrap();
    assert_eq!(current.status, UpgradeStatus::Current);
    assert_eq!(
        (current.layout_version, current.supported_layout_version),
        (1, 1)
    );
    assert_eq!(snapshot(&world.store()), before);

    let marker = world.store().join("annals.json");
    let mut found: Value = serde_json::from_str(&fs::read_to_string(&marker).unwrap()).unwrap();
    found["layout_version"] = json!(2);
    fs::write(&marker, found.to_string()).unwrap();
    let newer_before = snapshot(&world.store());
    let newer = world
        .engine()
        .upgrade_store(UpgradeRequest::default())
        .await
        .unwrap();
    assert_eq!(newer.status, UpgradeStatus::NewerLayout);
    assert_eq!(newer.layout_version, 2);
    assert_eq!(snapshot(&world.store()), newer_before);
}

#[tokio::test]
async fn an_upgrade_never_creates_a_store() {
    let world = World::named("demo");
    let missing = world
        .engine()
        .upgrade_store(UpgradeRequest::default())
        .await
        .unwrap_err();
    assert!(
        matches!(missing, OpsError::StoreMissing { .. }),
        "{missing}"
    );
    assert!(!world.store().exists());
}

fn erasing(document: &str, revision: impl ToString) -> EraseRequest {
    EraseRequest {
        document: document.to_owned(),
        revision: revision.to_string(),
        reason: Some("held a credential".to_owned()),
        ..EraseRequest::default()
    }
}

/// Every place under the Store whose bytes hold `text`.
fn holding(world: &World, text: &str) -> Vec<PathBuf> {
    snapshot(&world.store())
        .into_iter()
        .filter(|(path, bytes, _)| {
            let bytes = if path.extension().is_some_and(|ext| ext == "zst") {
                zstd::decode_all(bytes.as_slice()).unwrap()
            } else {
                bytes.clone()
            };
            bytes
                .windows(text.len())
                .any(|found| found == text.as_bytes())
        })
        .map(|(path, ..)| path)
        .collect()
}

#[tokio::test]
async fn erasing_an_earlier_revision_leaves_nothing_of_it() {
    let world = World::named("demo");
    let engine = world.engine();
    let first = doc(&engine, "Keys", &format!("{SECRET}\n")).await;
    let second = engine
        .revise(
            &[],
            request(
                json!({"document": "doc/keys", "base_revision": first.current_revision,
                           "body": "rotated\n"}),
            ),
        )
        .await
        .unwrap();
    let object = revision_file(&world, &first, first.current_revision);
    // What a writer that crashed mid-write leaves next to the object, however recently.
    let staged = object.with_extension("md#3");
    fs::write(&staged, SECRET).unwrap();
    assert_eq!(holding(&world, SECRET).len(), 2);

    let asked = erasing("doc/keys", first.current_revision);
    let about = engine.read_to_erase(&[], &asked).await.unwrap();
    assert!(about.erased.is_none() && about.body.contains(SECRET));
    let erased = engine.erase(&[], asked.clone()).await.unwrap();
    assert_eq!(erased.erased, Some(first.current_revision));
    assert_eq!(erased.revision, None);
    assert_eq!(erased.current_revision, second.current_revision);
    assert_eq!(erased.committed, Seq(3));
    assert!(!object.exists() && !staged.exists());
    assert_eq!(holding(&world, SECRET), Vec::<PathBuf>::new());
    let entry = fs::read_to_string(
        world
            .store()
            .join(format!("projects/demo/log/{}.json", Seq(3).key())),
    )
    .unwrap();
    let entry: Value = serde_json::from_str(&entry).unwrap();
    assert_eq!(entry["change"]["op"], "erased");
    assert_eq!(entry["change"]["rev"], json!(first.current_revision));

    let gone = engine
        .read(
            &[],
            request(json!({"document": "doc/keys", "revision": first.current_revision})),
        )
        .await
        .unwrap();
    let marker = gone.erased.as_ref().unwrap();
    assert_eq!(marker.seq, Seq(3));
    assert_eq!(marker.reason.as_deref(), Some("held a credential"));
    assert!(gone.body.is_empty());
    assert!(gone.markdown().contains("Erased in Change Log entry 3"));
    assert!(read(&engine, "doc/keys").await.erased.is_none());

    let history = engine
        .history(&[], request(json!({"document": "doc/keys"})))
        .await
        .unwrap();
    assert_eq!(history.changes[0].operation, Operation::Erased);
    assert_eq!(history.changes[0].revision, Some(first.current_revision));
    assert_eq!(history.changes[2].erased, Some(Seq(3)));
    assert!(history.markdown().contains("content erased in entry 3"));
    // The past is shown without what has been destroyed since.
    let then = engine
        .export(
            &[],
            ExportRequest {
                as_of: Some(Seq(1)),
                ..ExportRequest::default()
            },
        )
        .await
        .unwrap();
    assert!(then.files.is_empty());

    // Again is not a second entry: it only makes sure the content is gone.
    fs::create_dir_all(object.parent().unwrap()).unwrap();
    fs::write(&object, SECRET).unwrap();
    let again = engine.erase(&[], asked).await.unwrap();
    assert_eq!(again.committed, Seq(3));
    assert_eq!(codes(&again.meta.warnings), [WarningCode::AlreadyErased]);
    assert!(!object.exists());
}

#[tokio::test]
async fn erasing_a_journal_entry_rewrites_the_current_view() {
    let world = World::named("demo");
    let engine = world.engine();
    let first = append(&engine, "Plain news.").await;
    let second = append(&engine, &format!("Pasted {SECRET} by mistake.")).await;
    let erased_entry = second.revision.unwrap();
    assert_eq!(files(&world, "projects/demo/current/journal/main").len(), 2);

    // The latest Entry is also the Journal's current one, and Entries go one at a time.
    engine
        .erase(&[], erasing("journal/main", erased_entry))
        .await
        .unwrap();
    assert_eq!(holding(&world, SECRET), Vec::<PathBuf>::new());
    assert_eq!(files(&world, "projects/demo/current/journal/main").len(), 1);
    let latest = read(&engine, "journal/main").await;
    assert_eq!(latest.revision, erased_entry);
    assert!(latest.erased.is_some() && latest.body.is_empty());
    let earlier = engine
        .read(
            &[],
            request(json!({"document": "journal/main", "revision": first.revision})),
        )
        .await
        .unwrap();
    assert_eq!(earlier.body, "Plain news.");
    assert!(
        search(&engine, json!({"query": SECRET}))
            .await
            .results
            .is_empty()
    );
    assert_eq!(search(&engine, json!({})).await.results.len(), 1);
    let brief = engine.brief(&[], request(json!({}))).await.unwrap();
    assert!(brief.brief.contains("Plain news."), "{}", brief.brief);
    let resource = engine
        .read_resource(&[], "annals://demo/journal/main")
        .await
        .unwrap();
    assert!(
        resource.contains("Erased in Change Log entry 3"),
        "{resource}"
    );

    // The Journal goes on, and as a whole can still be removed and restored.
    let third = append(&engine, "Later.").await;
    engine
        .remove(
            &[],
            request(
                json!({"document": "journal/main", "base_revision": third.current_revision,
                           "reason": "done"}),
            ),
        )
        .await
        .unwrap();
    // Content can be destroyed without bringing the Document back to view.
    engine
        .erase(&[], erasing("journal/main", first.revision.unwrap()))
        .await
        .unwrap();
    engine
        .restore(&[], request(json!({"document": "journal/main"})))
        .await
        .unwrap();
    assert_eq!(files(&world, "projects/demo/current/journal/main").len(), 1);
}

#[tokio::test]
async fn a_frozen_adrs_current_revision_can_be_erased_because_nothing_can_replace_it() {
    let world = World::named("demo");
    let engine = world.engine();
    let written = adr(
        &engine,
        "Use vault",
        &format!("{SECRET} in [auth](repo:src/auth.rs).\n"),
    )
    .await;
    let request_erase = erasing("adr/use-vault", written.current_revision);
    let proposed = engine.erase(&[], request_erase.clone()).await.unwrap_err();
    assert!(
        matches!(proposed, OpsError::Rejected(Rejection::EraseCurrent { .. })),
        "{proposed}"
    );
    engine
        .set_adr_status(
            &[],
            request(
                json!({"document": "adr/use-vault", "base_revision": written.current_revision,
                           "status": "accepted"}),
            ),
        )
        .await
        .unwrap();
    let erased = engine.erase(&[], request_erase).await.unwrap();
    assert!(erased.references.is_empty());
    assert_eq!(holding(&world, SECRET), Vec::<PathBuf>::new());
    assert!(files(&world, "projects/demo/current/adr").is_empty());
    let shown = read(&engine, "adr/use-vault").await;
    assert!(shown.erased.is_some() && shown.body.is_empty() && shown.references.is_empty());
    assert_eq!(shown.title, "Use vault");
    // Still found by name, with nothing of the body.
    assert_eq!(
        found(&search(&engine, json!({"query": "vault"})).await),
        ["adr/use-vault"]
    );
    let repinned = engine
        .repin(
            &[],
            request(json!({"document": "adr/use-vault", "base_revision": shown.current_revision})),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(repinned, OpsError::Rejected(Rejection::Erased { .. })),
        "{repinned}"
    );
    engine
        .set_adr_status(
            &[],
            request(
                json!({"document": "adr/use-vault", "base_revision": shown.current_revision,
                           "status": "deprecated"}),
            ),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn what_cannot_be_erased_says_what_to_do_instead() {
    let world = World::named("demo");
    let engine = world.engine();
    let written = doc(&engine, "A", "x").await;
    let other = doc(&engine, "B", "y").await;
    let current = erasing("doc/a", written.current_revision);
    for refused in [
        engine.erase(&[], current.clone()).await.map(drop),
        engine.read_to_erase(&[], &current).await.map(drop),
    ] {
        let refused = refused.unwrap_err().to_string();
        assert!(refused.contains("Revise the Document"), "{refused}");
        assert!(!refused.contains("Restore the Document"), "{refused}");
    }
    let foreign = engine
        .erase(&[], erasing("doc/a", other.current_revision))
        .await
        .unwrap_err();
    assert!(matches!(foreign, OpsError::NotFound { .. }), "{foreign}");
    let nonsense = engine
        .erase(&[], erasing("doc/a", "latest"))
        .await
        .unwrap_err();
    assert!(matches!(nonsense, OpsError::InvalidInput(_)), "{nonsense}");
    let entry = append(&engine, "z").await;
    let blank = engine
        .erase(
            &[],
            EraseRequest {
                reason: Some(" ".to_owned()),
                ..erasing("journal/main", entry.current_revision)
            },
        )
        .await
        .unwrap_err();
    assert!(blank.to_string().contains("reason"), "{blank}");
    engine
        .remove(
            &[],
            request(
                json!({"document": "doc/a", "base_revision": written.current_revision,
                           "reason": "old"}),
            ),
        )
        .await
        .unwrap();
    let removed = engine.erase(&[], current.clone()).await.unwrap_err();
    assert!(
        removed.to_string().contains("Restore the Document first"),
        "{removed}"
    );
    let read_only = world.read_only().erase(&[], current).await.unwrap_err();
    assert!(matches!(read_only, OpsError::ReadOnly), "{read_only}");
    assert!(revision_file(&world, &written, written.current_revision).exists());
    assert_eq!(search(&engine, json!({})).await.meta.as_of, Some(Seq(4)));
}

#[tokio::test]
async fn only_docs_proposed_adrs_and_journals_are_removed_and_the_slug_is_freed() {
    let world = World::named("demo");
    let engine = world.engine();
    let remove = async |name: &str, base: &WriteResponse| {
        engine
            .remove(
                &[],
                request(
                    json!({"document": name, "base_revision": base.current_revision,
                               "reason": "obsolete"}),
                ),
            )
            .await
    };
    let plain = doc(&engine, "Plain", "x").await;
    let proposed = adr(&engine, "Maybe", "x").await;
    let accepted = adr(&engine, "Yes", "x").await;
    let rejected = adr(&engine, "No", "x").await;
    for (name, written, status) in [
        ("adr/yes", &accepted, "accepted"),
        ("adr/no", &rejected, "rejected"),
    ] {
        engine
            .set_adr_status(
                &[],
                request(
                    json!({"document": name, "base_revision": written.current_revision,
                               "status": status}),
                ),
            )
            .await
            .unwrap();
    }
    let journal = append(&engine, "news").await;
    for (name, written) in [("adr/yes", &accepted), ("adr/no", &rejected)] {
        let frozen = remove(name, written).await.unwrap_err();
        assert!(
            matches!(frozen, OpsError::Rejected(Rejection::Frozen { .. })),
            "{frozen}"
        );
    }
    for (name, written) in [
        ("doc/plain", &plain),
        ("adr/maybe", &proposed),
        ("journal/main", &journal),
    ] {
        assert!(remove(name, written).await.unwrap().removed);
    }
    // Every Slug is free again.
    let replacement = doc(&engine, "Plain", "new").await;
    adr(&engine, "Maybe", "new").await;
    let fresh = append(&engine, "other news").await;
    assert_ne!(replacement.id, plain.id);
    assert_ne!(fresh.id, journal.id);

    for (name, id) in [
        ("doc/plain", plain.id),
        ("adr/maybe", proposed.id),
        ("journal/main", journal.id),
    ] {
        // By the Slug it had, although a live Document holds that now.
        let taken = engine
            .restore(&[], request(json!({"document": name})))
            .await
            .unwrap_err();
        assert!(
            matches!(&taken, OpsError::Rejected(Rejection::RestoreSlugTaken { doc, .. }) if *doc == id),
            "{taken}"
        );
        assert!(taken.to_string().contains("--slug"), "{taken}");
        let back = engine
            .restore(
                &[],
                request(json!({"document": name, "slug": format!("old-{}", id.to_string().to_lowercase())})),
            )
            .await
            .unwrap();
        assert_eq!(back.id, id);
        assert!(!back.removed);
    }
}

#[tokio::test]
async fn a_store_that_disappears_is_reported() {
    let world = World::named("demo");
    let engine = world.engine();
    let before = doc(&engine, "A", "x").await;
    fs::remove_dir_all(world.store()).unwrap();
    let after = search(&engine, json!({})).await;
    assert!(after.results.is_empty());
    assert_eq!(codes(&after.meta.warnings), [WarningCode::StoreDisappeared]);
    assert_ne!(after.meta.store.id, before.meta.store.id);
    assert!(search(&engine, json!({})).await.meta.warnings.is_empty());
}

#[tokio::test]
async fn a_store_that_disappears_between_runs_is_reported_until_the_first_write() {
    let world = World::named("demo");
    let before = doc(&world.engine(), "A", "x").await;
    assert!(before.meta.warnings.is_empty());
    let reopened = search(&world.engine(), json!({})).await;
    assert!(reopened.meta.warnings.is_empty());

    fs::remove_dir_all(world.store()).unwrap();
    let error = world
        .read_only()
        .search(&[], request(json!({})))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, OpsError::StoreGone { id, .. } if *id == before.meta.store.id),
        "{error}"
    );
    assert!(!world.store().exists());

    // Reading does not settle it, so each new run says it again, once.
    for _ in 0..2 {
        let engine = world.engine();
        let after = search(&engine, json!({})).await;
        assert_eq!(codes(&after.meta.warnings), [WarningCode::StoreDisappeared]);
        assert!(
            after.meta.warnings[0]
                .message
                .contains(&before.meta.store.id)
        );
        assert!(search(&engine, json!({})).await.meta.warnings.is_empty());
    }
    let written = doc(&world.engine(), "B", "y").await;
    assert_eq!(
        codes(&written.meta.warnings),
        [WarningCode::StoreDisappeared]
    );
    let settled = search(&world.engine(), json!({})).await;
    assert!(settled.meta.warnings.is_empty());
}

#[tokio::test]
async fn a_restored_store_is_not_reported() {
    let world = World::named("demo");
    doc(&world.engine(), "A", "x").await;
    let backup = world.home.path().join("backup");
    fs::rename(world.store(), &backup).unwrap();
    let gone = search(&world.engine(), json!({})).await;
    assert_eq!(codes(&gone.meta.warnings), [WarningCode::StoreDisappeared]);
    fs::remove_dir_all(world.store()).unwrap();
    fs::rename(&backup, world.store()).unwrap();
    let back = search(&world.engine(), json!({})).await;
    assert!(back.meta.warnings.is_empty());
    assert_eq!(back.results.len(), 1);
}

#[tokio::test]
async fn another_store_or_checkout_is_not_a_disappearance() {
    let world = World::named("demo");
    doc(&world.engine(), "A", "x").await;

    // Another clone has an In-repo Store of its own.
    let clone = GitRepo::new();
    clone.write(".annals.toml", "project = \"demo\"\n");
    let elsewhere = search(&Engine::new(world.settings(&clone.path)), json!({})).await;
    assert!(elsewhere.meta.warnings.is_empty());

    // So has a Project that the User Config now maps to a Store it was never in.
    let shared = world.home.path().join("shared");
    world.user_config(&format!(
        "default_store = \"s\"\n[stores.s]\nurl = \"file://{}\"\n",
        shared.display()
    ));
    let switched = search(&world.engine(), json!({})).await;
    assert!(switched.meta.warnings.is_empty());
}

#[tokio::test]
async fn documents_are_resources() {
    let world = World::new();
    world
        .git
        .git(&["remote", "add", "origin", "git@example.invalid:me/demo.git"]);
    let engine = world.engine();
    doc(&engine, "A", "Body of A.").await;
    append(&engine, "First step.").await;
    append(&engine, "Second step.").await;
    let list = engine.resources(&[]).await.unwrap();
    let uris: Vec<&str> = list.resources.iter().map(|r| r.uri.as_str()).collect();
    assert_eq!(
        uris,
        [
            "annals://example.invalid/me/demo/doc/a",
            "annals://example.invalid/me/demo/journal/main"
        ]
    );
    let text = engine.read_resource(&[], uris[0]).await.unwrap();
    assert!(
        text.starts_with("---\nid: ") && text.ends_with("---\nBody of A."),
        "{text}"
    );
    let journal = engine.read_resource(&[], uris[1]).await.unwrap();
    assert!(
        journal.find("First step.").unwrap() < journal.find("Second step.").unwrap(),
        "{journal}"
    );
    for (uri, says) in [
        ("annals://another/doc/a", "was not found"),
        ("annals://example.invalid/me/demo/doc/zzz", "was not found"),
        ("https://example.invalid", "is not a Document resource"),
    ] {
        let error = engine.read_resource(&[], uri).await.unwrap_err();
        assert!(error.to_string().contains(says), "{uri}: {error}");
    }
    // Each Project among the roots lists its own.
    let second = World::named("second");
    doc(&second.engine(), "B", "x").await;
    let roots = [world.git.path.clone(), second.git.path.clone()];
    assert_eq!(engine.resources(&roots).await.unwrap().resources.len(), 3);
    engine
        .read_resource(&roots, "annals://second/doc/b")
        .await
        .unwrap();
}

#[tokio::test]
async fn a_brief_tells_what_happened_in_other_journals() {
    let world = World::named("demo");
    let engine = world.engine();
    for (journal, body) in [
        ("billing", "Old news"),
        ("billing", "Invoices are sent twice"),
    ] {
        engine
            .append_journal(&[], request(json!({"journal": journal, "body": body})))
            .await
            .unwrap();
    }
    engine
        .append_journal(&[], request(json!({"body": "On this branch"})))
        .await
        .unwrap();
    let brief = engine.brief(&[], request(json!({}))).await.unwrap().brief;
    let (_, others) = brief.split_once("## Latest in other Journals").unwrap();
    assert!(
        others.contains("journal/billing: Invoices are sent twice"),
        "{brief}"
    );
    assert!(!brief.contains("Old news"), "{brief}");
    assert_eq!(brief.matches("On this branch").count(), 1, "{brief}");
}

#[tokio::test]
async fn secrets_are_refused_and_never_repeated() {
    let world = World::named("demo");
    world.git.write(
        ".gitleaks.toml",
        "[[rules]]\nid = \"device-token\"\nregex = \'\'\'\\bdev_[a-z0-9]{12}\\b\'\'\'\n",
    );
    let engine = world.engine();
    let token = "dev_a1b2c3d4e5f6";
    let written = doc(&engine, "Tokens", "Kept in the vault.\n").await;
    let base = written.current_revision;
    let refusals = [
        engine
            .create(
                &[],
                request(json!({"kind": "doc", "title": "A", "body": format!("one\n{token}\n")})),
            )
            .await,
        engine
            .create(
                &[],
                request(json!({"kind": "doc", "title": format!("A {token}"), "body": "x"})),
            )
            .await,
        engine
            .append_journal(&[], request(json!({"body": format!("Used {token}")})))
            .await,
        engine
            .revise(
                &[],
                request(json!({
                    "document": "doc/tokens",
                    "base_revision": base,
                    "edits": [{"op": "replace", "find": "the vault", "replace": token}],
                })),
            )
            .await,
        engine
            .remove(
                &[],
                request(json!({"document": "doc/tokens", "base_revision": base, "reason": token})),
            )
            .await,
    ];
    for refused in refusals {
        let error = refused.unwrap_err();
        assert!(matches!(error, OpsError::Secret { .. }), "{error}");
        let said = error.to_string();
        assert!(
            said.contains("device-token") && !said.contains(token),
            "{said}"
        );
    }
    let log = engine.log(&[], request(json!({}))).await.unwrap();
    assert_eq!(log.changes.len(), 1, "nothing else was written");

    let allowed = format!("An example: {token} <!-- gitleaks:allow -->");
    engine
        .append_journal(&[], request(json!({"body": allowed})))
        .await
        .unwrap();

    world.git.write(
        ".gitleaks.toml",
        "[[rules]]\nid = \"x\"\nregex = \"(?!a)\"\n",
    );
    let warned = doc(&engine, "Other", "x").await;
    assert!(codes(&warned.meta.warnings).contains(&WarningCode::SecretRules));
}

#[tokio::test]
async fn a_search_that_finds_nothing_whole_says_that_it_is_partial() {
    let world = World::named("demo");
    let engine = world.engine();
    doc(&engine, "Choosing Effect", "For its typed errors.").await;
    let search = async |query: &str| {
        engine
            .search(&[], request(json!({"query": query})))
            .await
            .unwrap()
    };
    let whole = search("effect errors").await;
    assert!(whole.meta.warnings.is_empty());
    let partial = search("why did we choose Effect").await;
    assert_eq!(partial.results.len(), 1);
    assert_eq!(codes(&partial.meta.warnings), [WarningCode::PartialMatch]);
}
