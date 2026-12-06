//! The operations layer against temporary repositories, In-repo Stores and the `ScanIndex`.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use common::GitRepo;
use mcp_docs_core::credentials::Host;
use mcp_docs_core::document::{AdrStatus, slugify};
use mcp_docs_core::index::{Index, ScanIndex};
use mcp_docs_core::ops::{
    BRIEF_LIMIT, Engine, IndexFactory, Markdown, Operation, OpsError, ReadResponse, SearchResponse,
    Settings, WarningCode, WriteResponse,
};
use mcp_docs_core::reference::Staleness;
use mcp_docs_core::state::Rejection;
use mcp_docs_core::store::Seq;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempfile::TempDir;

const MISSING_ID: &str = "00000000000000000000000000";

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
            .write(".mcp-docs.toml", &format!("project = \"{project}\"\n"));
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
            sweep: true,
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
        self.git.full(".mcp-docs")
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

fn codes(warnings: &[mcp_docs_core::ops::Warning]) -> Vec<WarningCode> {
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
    assert!(!linked.join(".mcp-docs").exists());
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
    assert!(error.to_string().contains("mcp-docs setup"), "{error}");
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
    spelled.user_config("default_store = \"here\"\n[stores.here]\nurl = \"file://.mcp-docs\"\n");
    doc(&spelled.engine(), "A", "x").await;
    assert!(spelled.store().join(".gitignore").is_file());

    world.user_config("default_store = [");
    let error = engine.brief(&[], request(json!({}))).await.unwrap_err();
    assert!(matches!(error, OpsError::Config(_)), "{error}");

    world.user_config("");
    world.git.write(".mcp-docs.toml", "project = \"Bad Id\"\n");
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
    assert!(error.to_string().contains("mcp-docs store add"), "{error}");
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
    let status = |status: &str, base: &mcp_docs_core::store::RevId| {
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
        OpsError::Rejected(Rejection::SlugTaken { .. })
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
    assert!(seen.markdown().contains("upgrade mcp-docs"));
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
        assert!(error.to_string().contains("Upgrade mcp-docs"), "{error}");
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

#[tokio::test]
async fn startup_sweeps_old_staging_files() {
    let world = World::named("demo");
    doc(&world.engine(), "A", "x").await;
    let leftover = world.store().join("projects/demo/log/leftover.json#1");
    let recent = world.store().join("projects/demo/log/recent.json#2");
    for path in [&leftover, &recent] {
        fs::write(path, "x").unwrap();
    }
    fs::File::options()
        .write(true)
        .open(&leftover)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(48 * 60 * 60))
        .unwrap();
    read(&world.engine(), "doc/a").await;
    assert!(!leftover.exists() && recent.exists());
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
            "mcp-docs://example.invalid/me/demo/doc/a",
            "mcp-docs://example.invalid/me/demo/journal/main"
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
        ("mcp-docs://another/doc/a", "was not found"),
        (
            "mcp-docs://example.invalid/me/demo/doc/zzz",
            "was not found",
        ),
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
        .read_resource(&roots, "mcp-docs://second/doc/b")
        .await
        .unwrap();
}
