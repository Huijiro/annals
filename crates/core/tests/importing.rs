//! `import` through the operations layer: Nygard and MADR records, other Markdown, and what a
//! second run, a dry run and `--remove` do.

mod common;

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use annals_core::credentials::Host;
use annals_core::document::{AdrStatus, Kind};
use annals_core::index::{Index, ScanIndex};
use annals_core::ops::{
    Engine, FrontmatterOutput, ImportItem, ImportRequest, ImportResponse, IndexFactory, Markdown,
    OpsError, ReadResponse, Settings,
};
use annals_core::reference::Staleness;
use annals_core::store::Seq;
use common::GitRepo;
use serde_json::{Value, json};
use tempfile::TempDir;

const SECRET: &str = "THISISAVERYLONGANDVERYOBVIOUSTESTVALUE";

fn index() -> IndexFactory {
    Arc::new(|_, project| {
        let index: Arc<dyn Index> = Arc::new(ScanIndex::new(project));
        Box::pin(async move { Ok(index) })
    })
}

struct World {
    git: GitRepo,
    home: TempDir,
}

impl World {
    fn new() -> Self {
        let world = Self {
            git: GitRepo::new(),
            home: tempfile::tempdir().unwrap(),
        };
        world.git.write(".annals.toml", "project = \"imported\"\n");
        world
    }

    fn engine(&self) -> Engine {
        Engine::new(Settings {
            host: Arc::new(Host::current()),
            cwd: self.git.path.clone(),
            config_path: Some(self.home.path().join("config.toml")),
            read_only: false,
            index: index(),
            sync_interval: Duration::ZERO,
            sweep_stamps: None,
            seen: None,
            mirrors: None,
            skill_version: None,
        })
    }

    /// Commits the file as somebody else, at a fixed time.
    fn commit_as_author(&self, message: &str) -> String {
        self.git.git(&["add", "-A"]);
        self.git.git(&[
            "commit",
            "--quiet",
            "-m",
            message,
            "--author=Original Writer <writer@example.invalid>",
            "--date=2019-05-06T07:08:09Z",
        ]);
        self.git.git(&["rev-parse", "HEAD"])
    }

    async fn try_import(&self, request: ImportRequest) -> Result<ImportResponse, OpsError> {
        self.engine().import(&[], request).await
    }

    async fn import(&self, paths: &[&str]) -> ImportResponse {
        self.try_import(request(paths)).await.unwrap()
    }

    async fn read(&self, document: &str) -> ReadResponse {
        let request = serde_json::from_value(json!({"document": document})).unwrap();
        self.engine().read(&[], request).await.unwrap()
    }
}

fn request(paths: &[&str]) -> ImportRequest {
    ImportRequest {
        paths: paths.iter().map(|&path| path.to_owned()).collect(),
        ..ImportRequest::default()
    }
}

fn item<'a>(response: &'a ImportResponse, source: &str) -> &'a ImportItem {
    response
        .documents
        .iter()
        .find(|item| item.source == source)
        .unwrap_or_else(|| panic!("{source} was not imported: {}", response.markdown()))
}

fn envelope(read: &ReadResponse) -> Value {
    serde_json::to_value(&read.envelope).unwrap()
}

fn nygard(world: &World) {
    world.git.write(
        "doc/adr/0001-record-decisions.md",
        "# 1. Record decisions\n\nDate: 2018-01-02\n\n## Status\n\nSuperceded by \
         [2. Use Markdown](0002-use-markdown.md)\n\n## Context\n\nWe forget.\n",
    );
    world.git.write(
        "doc/adr/0002-use-markdown.md",
        "# 2. Use Markdown\n\nDate: 2018-02-03\n\n## Status\n\nAccepted\n\nSupercedes \
         [1. Record decisions](0001-record-decisions.md)\n\nSuperceded by \
         [3. Use a Store](0003-use-a-store.md)\n\n## Context\n\nFiles.\n",
    );
    world.git.write(
        "doc/adr/0003-use-a-store.md",
        "# 3. Use a Store\n\nDate: 2018-03-04\n\n## Status\n\nAccepted\n\nSupercedes \
         [2. Use Markdown](0002-use-markdown.md)\n\n## Context\n\nSee [the code]\
         (../../src/auth.rs#L1) and [ADR 1](0001-record-decisions.md).\n",
    );
}

#[tokio::test]
async fn nygard_records_keep_their_chain_numbers_and_dates() {
    let world = World::new();
    nygard(&world);
    let commit = world.commit_as_author("decisions");

    let response = world.import(&["doc/adr"]).await;
    assert_eq!(response.documents.len(), 3, "{}", response.markdown());
    let order: Vec<&str> = response
        .documents
        .iter()
        .map(|item| item.document.as_str())
        .collect();
    assert_eq!(
        order,
        [
            "adr/record-decisions",
            "adr/use-markdown",
            "adr/use-a-store"
        ]
    );

    let first = world.read("adr/0001-record-decisions").await;
    let second = world.read("adr/use-markdown").await;
    let third = world.read("adr/0003-use-a-store").await;
    assert_eq!(first.slug.as_str(), "record-decisions");
    assert_eq!(first.title, "Record decisions");
    for read in [&first, &second, &third] {
        assert_eq!(read.status, Some(AdrStatus::Accepted), "{}", read.document);
    }
    // Only the newer ADR records that it supersedes; the older one's state follows.
    assert_eq!(first.superseded_by, [second.id]);
    assert_eq!(second.superseded_by, [third.id]);
    assert!(third.superseded_by.is_empty());
    let supersedes = |read: &ReadResponse| match &read.frontmatter {
        FrontmatterOutput::Document(frontmatter) => frontmatter.supersedes,
        FrontmatterOutput::JournalEntry(_) => panic!("not a Journal"),
    };
    assert_eq!(supersedes(&first), None);
    assert_eq!(supersedes(&second), Some(first.id));
    assert_eq!(supersedes(&third), Some(second.id));

    let envelope = envelope(&third);
    assert_eq!(envelope["at"], "2018-03-04T00:00:00Z");
    assert_eq!(envelope["author"]["name"], "Original Writer");
    assert_eq!(envelope["imported"]["path"], "doc/adr/0003-use-a-store.md");
    assert_eq!(envelope["imported"]["commit"], commit.as_str());
    assert_eq!(envelope["dirty"], false);
    assert!(
        third.body.contains("[the code](repo:src/auth.rs#L1)"),
        "{}",
        third.body
    );
    assert!(
        third
            .body
            .contains("[ADR 1](annals://imported/adr/record-decisions)"),
        "{}",
        third.body
    );
    let pins = envelope["pins"].as_array().unwrap();
    assert_eq!(pins.len(), 1);
    assert_eq!(pins[0]["path"], "src/auth.rs");
    assert_eq!(third.references[0].staleness, Staleness::Fresh);
}

#[tokio::test]
async fn madr_records_and_other_markdown() {
    let world = World::new();
    world.git.write(
        "docs/decisions/0001-pick-a-database.md",
        "---\nstatus: superseded by [ADR-0002](0002-pick-again.md)\ndate: 2020-01-01\n---\n\
         # Pick a database\n\n## Context and Problem Statement\n\nWhich?\n",
    );
    world.git.write(
        "docs/decisions/0002-pick-again.md",
        "---\nstatus: accepted\n---\n# Pick again\n\n## Context and Problem Statement\n\nStill.\n",
    );
    world.git.write(
        "docs/decisions/0003-maybe.md",
        "# Maybe\n\n* Status: proposed\n* Date: 2020-03-03\n\n## Context and Problem Statement\n",
    );
    world.git.write(
        "docs/decisions/0004-gone.md",
        "# Gone\n\n* Status: superseded by ADR-0099\n\n## Context\n",
    );
    world.git.write(
        "docs/decisions/README.md",
        "# Decisions\n\n- [Maybe](0003-maybe.md)\n",
    );
    world.git.write(
        "CONTEXT.md",
        "# Glossary\n\n[Code](src/), [one file][auth], [missing](nope.md), [web]\
         (https://example.invalid/x.md), [decision](docs/decisions/0002-pick-again.md#why).\n\n\
         ![logo](src/logo.png)\n\n[auth]: src/auth.rs\n",
    );
    world.git.write("docs/guide/README.md", "# Guide\n");
    world.commit_as_author("docs");

    let response = world.import(&["docs", "CONTEXT.md", "CONTEXT.md"]).await;
    assert_eq!(response.documents.len(), 7, "{}", response.markdown());
    assert!(response.skipped.is_empty());

    let old = world.read("adr/pick-a-database").await;
    let new = world.read("adr/pick-again").await;
    assert_eq!(old.status, Some(AdrStatus::Accepted));
    assert_eq!(old.superseded_by, [new.id]);
    assert_eq!(envelope(&old)["at"], "2020-01-01T00:00:00Z");
    // Without a date of its own, the file's history says when.
    assert_eq!(envelope(&new)["at"], "2019-05-06T07:08:09Z");
    assert_eq!(
        world.read("adr/maybe").await.status,
        Some(AdrStatus::Proposed)
    );
    let gone = item(&response, "docs/decisions/0004-gone.md");
    assert_eq!(gone.status, Some(AdrStatus::Deprecated));
    assert!(
        gone.notes.iter().any(|note| note.contains("ADR-0099")),
        "{:?}",
        gone.notes
    );

    let glossary = world.read("doc/context").await;
    assert_eq!(glossary.title, "Glossary");
    assert_eq!(glossary.kind, Kind::Doc);
    assert_eq!(
        glossary.body,
        "[Code](repo:src/), [one file][auth], [missing](nope.md), [web]\
         (https://example.invalid/x.md), [decision]\
         (annals://imported/adr/pick-again#why).\n\n![logo](src/logo.png)\n\n\
         [auth]: repo:src/auth.rs\n"
    );
    assert_eq!(glossary.references.len(), 2);
    // Two READMEs cannot both be `readme`.
    assert_eq!(
        item(&response, "docs/decisions/README.md").document,
        "doc/readme"
    );
    assert_eq!(
        item(&response, "docs/guide/README.md").document,
        "doc/guide-readme"
    );
}

#[tokio::test]
async fn a_dry_run_writes_nothing() {
    let world = World::new();
    nygard(&world);
    world.commit_as_author("decisions");

    let response = world
        .try_import(ImportRequest {
            dry_run: true,
            remove: true,
            ..request(&["doc/adr"])
        })
        .await
        .unwrap();
    assert!(response.dry_run);
    assert_eq!(response.documents.len(), 3);
    let third = item(&response, "doc/adr/0003-use-a-store.md");
    assert_eq!(third.supersedes.as_deref(), Some("adr/use-markdown"));
    assert_eq!(third.aliases[0].as_str(), "0003-use-a-store");
    assert_eq!(third.status, Some(AdrStatus::Accepted));
    assert!(
        third
            .links
            .iter()
            .any(|link| link.to == "repo:src/auth.rs#L1")
    );
    assert_eq!(third.committed, None);
    assert_eq!(response.removed.len(), 3);
    assert!(response.markdown().contains("Nothing was written"));
    assert!(!world.git.full(".annals").exists());
    assert_eq!(world.git.git(&["status", "--porcelain"]), "");
}

#[tokio::test]
async fn running_again_does_not_duplicate() {
    let world = World::new();
    nygard(&world);
    world.git.write("notes.md", "# Notes\n\nOne.\n");
    world.commit_as_author("docs");
    let first = world
        .import(&["doc/adr/0001-record-decisions.md", "notes.md"])
        .await;
    assert_eq!(first.documents.len(), 2);

    // The rest arrives later: it links to, and supersedes, what is already there.
    world.git.write("notes.md", "# Notes\n\nTwo.\n");
    let second = world.import(&["doc/adr", "notes.md"]).await;
    assert_eq!(second.documents.len(), 2, "{}", second.markdown());
    let reasons: Vec<(&str, &str)> = second
        .skipped
        .iter()
        .map(|skipped| (skipped.source.as_str(), skipped.reason.as_str()))
        .collect();
    assert_eq!(
        reasons,
        [
            (
                "doc/adr/0001-record-decisions.md",
                "already imported as adr/record-decisions"
            ),
            (
                "notes.md",
                "changed since it was imported as doc/notes. Revise that Document instead"
            ),
        ]
    );
    let old = world.read("adr/record-decisions").await;
    assert_eq!(old.superseded_by, [world.read("adr/use-markdown").await.id]);
    assert!(
        world
            .read("adr/use-a-store")
            .await
            .body
            .contains("(annals://imported/adr/record-decisions)")
    );

    let third = world.import(&["doc/adr", "notes.md"]).await;
    assert!(third.documents.is_empty(), "{}", third.markdown());
    assert_eq!(third.skipped.len(), 4);
    assert_eq!(third.meta.as_of, second.meta.as_of);
}

#[tokio::test]
async fn remove_deletes_only_what_is_held() {
    let world = World::new();
    world.git.write("a.md", "# A\n\nOne.\n");
    world.git.write("b.md", "# B\n\nOne.\n");
    world.commit_as_author("docs");
    world.import(&["a.md", "b.md"]).await;
    world.git.write("b.md", "# B\n\nChanged.\n");
    world
        .git
        .write("untracked.md", &format!("# C\n\n{SECRET}\n"));
    let head = world.git.git(&["rev-parse", "HEAD"]);

    let response = world
        .try_import(ImportRequest {
            remove: true,
            ..request(&["a.md", "b.md", "untracked.md"])
        })
        .await
        .unwrap();
    assert_eq!(response.removed, ["a.md", "untracked.md"]);
    assert!(!world.git.full("a.md").exists());
    assert!(!world.git.full("untracked.md").exists());
    assert!(world.git.full("b.md").exists());
    // The deletion is left for the user to commit.
    assert_eq!(world.git.git(&["rev-parse", "HEAD"]), head);
    assert!(
        world
            .git
            .git(&["status", "--porcelain"])
            .contains("D  a.md")
    );
    let untracked = world.read("doc/untracked").await;
    let envelope = envelope(&untracked);
    assert_eq!(envelope["imported"]["commit"], Value::Null);
    assert_eq!(envelope["author"]["name"], "Test");
    assert_eq!(envelope["dirty"], true);
}

#[tokio::test]
async fn a_journal_only_when_asked() {
    let world = World::new();
    world.git.write("log/today.md", "# Today\n\nDid things.\n");
    world.git.write("log/empty.md", "\n");
    world.commit_as_author("log");

    let response = world
        .try_import(ImportRequest {
            kind: Some(Kind::Journal),
            ..request(&["log"])
        })
        .await
        .unwrap();
    assert_eq!(response.documents.len(), 1);
    assert_eq!(response.skipped[0].source, "log/empty.md");
    let entry = world.read("journal/today").await;
    assert_eq!(entry.body, "# Today\n\nDid things.\n");
    assert_eq!(envelope(&entry)["imported"]["path"], "log/today.md");
}

#[tokio::test]
async fn bad_input_writes_nothing() {
    let world = World::new();
    world.git.write("good.md", "# Good\n");
    world.git.write("bad.md", "# Bad\n\n[out](repo:../x)\n");
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("o.md"), "# O\n").unwrap();
    let outside = outside.path().join("o.md").display().to_string();

    for paths in [
        vec!["good.md", "bad.md"],
        vec!["good.md", "nothing.md"],
        vec!["good.md", outside.as_str()],
        Vec::new(),
    ] {
        let error = world.try_import(request(&paths)).await.unwrap_err();
        assert!(
            matches!(error, OpsError::InvalidInput(_)),
            "{paths:?}: {error}"
        );
    }
    let nothing = world.import(&["good.md"]).await;
    assert_eq!(nothing.documents[0].committed, Some(Seq::FIRST));
}

#[tokio::test]
async fn a_file_with_a_secret_is_left_where_it_is() {
    let world = World::new();
    world.git.write(
        ".gitleaks.toml",
        "[allowlist]\npaths = [\"^docs/samples/\"]\n[[rules]]\nid = \"device-token\"\nregex = \
         \"dev_[a-z0-9]{12}\"\n",
    );
    let token = "dev_a1b2c3d4e5f6";
    world
        .git
        .write("docs/leak.md", &format!("# Leak\n\n{token}\n"));
    world
        .git
        .write("docs/samples/a.md", &format!("# Sample\n\n{token}\n"));
    world.git.write("docs/fine.md", "# Fine\n");
    world.commit_as_author("docs");
    let response = world
        .try_import(ImportRequest {
            remove: true,
            ..request(&["docs"])
        })
        .await
        .unwrap();
    assert_eq!(response.documents.len(), 2, "{}", response.markdown());
    let [skipped] = response.skipped.as_slice() else {
        panic!("{:?}", response.skipped);
    };
    assert_eq!(skipped.source, "docs/leak.md");
    assert!(skipped.reason.contains("line 3") && skipped.reason.contains("device-token"));
    assert!(!skipped.reason.contains(token));
    assert!(world.git.full("docs/leak.md").exists());
    assert!(!world.git.full("docs/fine.md").exists());
}
