//! The SQLite Index, fed by real histories written through the Project handle.

mod common;

use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;

use annals_core::document::{AdrStatus, DocRef, Kind, Slug};
use annals_core::index::sqlite::SqliteIndex;
use annals_core::index::{CatchUp, Index, IndexError, SearchHit, SearchPage, SearchQuery};
use annals_core::project::{Committed, NewDocument, NewEntry, Project, Revise, WriteContext};
use annals_core::store::{DocId, ProjectId, RevId, Seq, Store, open_store};
use common::{GitRepo, detached};
use rusqlite::Connection;
use tempfile::TempDir;

fn id() -> ProjectId {
    ProjectId::new("demo").unwrap()
}

fn slug(text: &str) -> Slug {
    Slug::new(text).unwrap()
}

fn doc(slug_text: &str, title: &str, body: &str) -> NewDocument {
    NewDocument {
        kind: Kind::Doc,
        slug: slug(slug_text),
        title: title.to_owned(),
        tags: Vec::new(),
        body: body.to_owned(),
        adr_status: None,
        supersedes: None,
    }
}

fn adr(slug_text: &str, title: &str, body: &str) -> NewDocument {
    NewDocument {
        kind: Kind::Adr,
        ..doc(slug_text, title, body)
    }
}

fn tagged(mut new: NewDocument, tags: &[&str]) -> NewDocument {
    new.tags = tags.iter().map(|tag| (*tag).to_owned()).collect();
    new
}

fn note(journal: &str, body: &str, tags: &[&str]) -> NewEntry {
    NewEntry {
        journal: Some(DocRef::Slug(Kind::Journal, slug(journal))),
        body: body.to_owned(),
        tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
        corrects: None,
    }
}

fn revise(base: RevId, body: &str) -> Revise {
    Revise {
        base,
        body: body.to_owned(),
        slug: None,
        title: None,
        tags: None,
    }
}

fn text(text: &str) -> SearchQuery {
    SearchQuery {
        text: Some(text.to_owned()),
        limit: 50,
        ..SearchQuery::default()
    }
}

fn recent() -> SearchQuery {
    SearchQuery {
        limit: 50,
        ..SearchQuery::default()
    }
}

fn docs(page: &SearchPage) -> Vec<DocId> {
    page.hits.iter().map(|hit| hit.doc).collect()
}

fn titles(page: &SearchPage) -> Vec<&str> {
    page.hits.iter().map(|hit| hit.title.as_str()).collect()
}

fn made(committed: &Committed) -> (DocId, RevId) {
    (
        committed.entry.change.doc().unwrap(),
        committed.entry.change.revision().unwrap(),
    )
}

struct Fixture {
    temp: TempDir,
    store: Arc<dyn Store>,
    project: Project,
    index: SqliteIndex,
}

impl Fixture {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let store = open_store("memory://", None).await.unwrap();
        let project = Project::open(store.clone(), id()).await.unwrap();
        let index = SqliteIndex::open(temp.path().join("index.db"), id())
            .await
            .unwrap();
        Self {
            temp,
            store,
            project,
            index,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    async fn open(&self, name: &str) -> SqliteIndex {
        SqliteIndex::open(self.path(name), id()).await.unwrap()
    }

    async fn create(&self, new: NewDocument) -> (DocId, RevId) {
        made(&self.project.create(&detached(), new).await.unwrap())
    }

    async fn append(&self, context: &WriteContext, new: NewEntry) -> (DocId, RevId) {
        made(&self.project.append_journal(context, new).await.unwrap())
    }

    async fn catch_up_into(&self, index: &SqliteIndex) -> CatchUp {
        let state = self.project.state().await;
        index.catch_up(self.store.as_ref(), &state).await.unwrap()
    }

    async fn catch_up(&self) -> CatchUp {
        self.catch_up_into(&self.index).await
    }

    async fn search(&self, query: &SearchQuery) -> SearchPage {
        self.index.search(query).await.unwrap()
    }

    async fn head(&self) -> Seq {
        self.project.state().await.head().unwrap()
    }
}

/// A history with every kind of change in it.
async fn history(fixture: &Fixture) {
    let context = detached();
    let project = &fixture.project;
    let (auth, auth_rev) = fixture
        .create(tagged(
            doc("auth", "Auth flow", "Tokens are checked by verify_token.\n"),
            &["auth", "security"],
        ))
        .await;
    let (old, old_rev) = fixture
        .create(adr("use-mysql", "Use MySQL", "We store rows.\n"))
        .await;
    project
        .set_adr_status(&context, &old.into(), old_rev, AdrStatus::Accepted)
        .await
        .unwrap();
    let (_, new_rev) = fixture
        .create(NewDocument {
            supersedes: Some(old.into()),
            ..adr("use-postgres", "Use Postgres", "We store rows better.\n")
        })
        .await;
    fixture
        .append(&context, note("work", "Started on tokens.\n", &["auth"]))
        .await;
    project
        .set_adr_status(
            &context,
            &DocRef::Slug(Kind::Adr, slug("use-postgres")),
            new_rev,
            AdrStatus::Accepted,
        )
        .await
        .unwrap();
    project
        .revise(
            &context,
            &auth.into(),
            Revise {
                slug: Some(slug("login")),
                title: Some("Login flow".to_owned()),
                ..revise(auth_rev, "Sessions replaced the old scheme.\n")
            },
        )
        .await
        .unwrap();
    fixture
        .append(&context, note("work", "Finished the tokens.\n", &[]))
        .await;
    let (gone, gone_rev) = fixture
        .create(doc("scratch", "Scratch", "Temporary rows.\n"))
        .await;
    project
        .remove(&context, &gone.into(), gone_rev, "done with it")
        .await
        .unwrap();
}

async fn snapshot(index: &SqliteIndex) -> Vec<SearchPage> {
    let everything = SearchQuery {
        include_removed: true,
        include_superseded: true,
        ..recent()
    };
    let queries = [
        recent(),
        everything.clone(),
        text("tokens"),
        text("rows"),
        text("login"),
        text("auth"),
        SearchQuery {
            text: Some("rows".to_owned()),
            ..everything
        },
    ];
    let mut pages = Vec::new();
    for query in &queries {
        pages.push(index.search(query).await.unwrap());
    }
    pages
}

#[tokio::test]
async fn a_title_hit_ranks_above_a_body_hit() {
    let fixture = Fixture::new().await;
    let (body, _) = fixture
        .create(doc(
            "notes",
            "Notes",
            "Caching, caching and more caching.\n",
        ))
        .await;
    let (title, _) = fixture
        .create(doc("layer", "Caching", "How the layer works.\n"))
        .await;
    let (tag, _) = fixture
        .create(tagged(
            doc("other", "Other", "Unrelated words.\n"),
            &["caching"],
        ))
        .await;
    fixture
        .create(doc("noise", "Noise", "Nothing here.\n"))
        .await;
    fixture.catch_up().await;

    let page = fixture.search(&text("caching")).await;
    assert_eq!(docs(&page)[0], title);
    let mut found = docs(&page);
    found.sort();
    let mut expected = vec![body, title, tag];
    expected.sort();
    assert_eq!(found, expected);
    assert_eq!(page.as_of, Some(fixture.head().await));
    assert!(!page.may_be_behind);
    let by_body = page.hits.iter().find(|hit| hit.doc == body).unwrap();
    assert!(by_body.snippet.contains("Caching, caching"));
    assert_eq!(by_body.journal_entry, None);
}

#[tokio::test]
async fn code_identifiers_and_paths_are_search_terms() {
    let fixture = Fixture::new().await;
    let (code, _) = fixture
        .create(doc(
            "code",
            "Checks",
            "Call verify_token in src/auth.rs, then read the café menu.\n",
        ))
        .await;
    let (prose, _) = fixture
        .create(doc("prose", "Prose", "We verify the token elsewhere.\n"))
        .await;
    fixture.catch_up().await;

    let found = async |query: &str| docs(&fixture.search(&text(query)).await);
    assert_eq!(found("verify_token").await[0], code);
    // An identifier is found by its words, in any form, but best by its name.
    let either = found("verify").await;
    assert!(either.contains(&code) && either.contains(&prose));
    assert_eq!(found("tokens").await.len(), 2);
    assert_eq!(found("src/auth.rs").await, [code]);
    assert_eq!(found("CAFE").await, [code]);
    assert_eq!(found("verify_token menu").await, [code]);
    assert_eq!(found("verify_token elsewhere").await, [prose]);
    // Nothing in a user's text is query syntax.
    for awkward in [
        "\"",
        "a\"b",
        "-",
        "->",
        "title:checks",
        "NOT",
        "verify AND (",
        "*",
        "^menu",
        "x\0y",
        "NEAR(a b)",
        "' OR 1=1 --",
    ] {
        fixture.search(&text(awkward)).await;
    }
    assert_eq!(found("-menu:").await, [code]);
    assert_eq!(found("\"verify_token\" menu").await, [code]);
    assert_eq!(found("-> ::").await, []);
    assert_eq!(found("   ").await.len(), 2);
}

#[tokio::test]
async fn words_are_found_in_other_forms_and_in_part() {
    let fixture = Fixture::new().await;
    for (name, title, body) in [
        ("tenancy", "Tenancy", "Every query takes a `customerId`."),
        ("rooms", "Rooms", "Each customer id owns rooms."),
        ("effect", "Choosing Effect", "We chose it for typed errors."),
    ] {
        fixture.create(doc(name, title, body)).await;
    }
    fixture.catch_up().await;
    for (query, wanted) in [
        ("customer id", &["Rooms", "Tenancy"][..]),
        ("customerId", &["Rooms", "Tenancy"]),
        ("queries", &["Tenancy"]),
        ("typed error", &["Choosing Effect"]),
    ] {
        let page = fixture.search(&text(query)).await;
        let mut found = titles(&page);
        found.sort_unstable();
        assert_eq!(found, wanted, "{query}");
        assert!(!page.partial, "{query}");
    }

    let page = fixture.search(&text("why did we choose Effect")).await;
    assert_eq!(titles(&page)[0], "Choosing Effect");
    assert!(page.partial);
    let one = SearchQuery {
        limit: 1,
        ..text("absent customer room")
    };
    let first = fixture.search(&one).await;
    let next = fixture
        .search(&SearchQuery {
            cursor: first.next_cursor.clone(),
            ..one
        })
        .await;
    assert!(first.partial && next.partial);
    assert_ne!(titles(&first), titles(&next));
    assert!(fixture.search(&text("absent")).await.hits.is_empty());
}

#[tokio::test]
async fn every_filter_narrows_the_hits() {
    let fixture = Fixture::new().await;
    let repo = GitRepo::new();
    let (guide, _) = fixture
        .create(tagged(
            doc("guide", "Guide", "shared words\n"),
            &["api", "auth"],
        ))
        .await;
    let (proposal, _) = fixture
        .create(tagged(
            adr("proposal", "Proposal", "shared words\n"),
            &["api"],
        ))
        .await;
    let (decided, decided_rev) = fixture
        .create(adr("decided", "Decided", "shared words\n"))
        .await;
    fixture
        .project
        .set_adr_status(
            &detached(),
            &decided.into(),
            decided_rev,
            AdrStatus::Accepted,
        )
        .await
        .unwrap();
    let context = repo.context();
    let (journal, on_main) = fixture
        .append(&context, note("work", "shared words on main\n", &["auth"]))
        .await;
    repo.git(&["checkout", "--quiet", "-b", "feature/x"]);
    let (_, on_feature) = fixture
        .append(&context, note("work", "shared words on a branch\n", &[]))
        .await;
    fixture.catch_up().await;

    let found = async |query: SearchQuery| {
        let mut found = docs(&fixture.search(&query).await);
        found.sort();
        found
    };
    let sorted = |mut docs: Vec<DocId>| {
        docs.sort();
        docs
    };
    // Filters work the same with and without text.
    for base in [recent(), text("shared")] {
        let with = |change: &dyn Fn(&mut SearchQuery)| {
            let mut query = base.clone();
            change(&mut query);
            query
        };
        assert_eq!(
            found(with(&|_| {})).await,
            sorted(vec![guide, proposal, decided, journal, journal])
        );
        assert_eq!(
            found(with(&|q| q.kinds = vec![Kind::Doc, Kind::Journal])).await,
            sorted(vec![guide, journal, journal])
        );
        assert_eq!(
            found(with(&|q| q.adr_statuses = vec![AdrStatus::Accepted])).await,
            [decided]
        );
        assert_eq!(
            found(with(
                &|q| q.adr_statuses = vec![AdrStatus::Proposed, AdrStatus::Accepted]
            ))
            .await,
            sorted(vec![proposal, decided])
        );
        assert_eq!(
            found(with(&|q| q.tags = vec!["api".to_owned()])).await,
            sorted(vec![guide, proposal])
        );
        assert_eq!(
            found(with(&|q| q.tags = vec!["api".to_owned(), "auth".to_owned()])).await,
            [guide]
        );
        assert_eq!(
            found(with(&|q| q.tags = vec!["auth".to_owned()])).await,
            sorted(vec![guide, journal])
        );
        assert_eq!(
            found(with(&|q| q.only_docs = Some(vec![guide, decided]))).await,
            sorted(vec![guide, decided])
        );
        assert_eq!(found(with(&|q| q.only_docs = Some(Vec::new()))).await, []);

        let page = fixture
            .search(&with(&|q| q.branch = Some("feature/x".to_owned())))
            .await;
        assert_eq!(page.hits.len(), 1);
        let hit = &page.hits[0];
        assert_eq!(
            (hit.doc, hit.kind, hit.journal_entry, hit.branch.as_deref()),
            (journal, Kind::Journal, Some(on_feature), Some("feature/x"))
        );
        let page = fixture
            .search(&with(&|q| q.branch = Some("main".to_owned())))
            .await;
        // Documents were written without a checkout, and a branch only matches Entries.
        assert_eq!(page.hits.len(), 1);
        assert_eq!(page.hits[0].journal_entry, Some(on_main));
        assert_eq!(page.hits[0].tags, ["auth"]);
    }

    let all = fixture.search(&recent()).await;
    let times: Vec<_> = all.hits.iter().map(|hit| hit.at).collect();
    assert!(times.is_sorted_by(|newer, older| newer >= older));
    assert_eq!(all.hits[0].journal_entry, Some(on_feature));
    assert_eq!(all.hits[0].snippet, "shared words on a branch");
    // Both ends of a date range are included.
    let range = SearchQuery {
        since: Some(times[3]),
        until: Some(times[1]),
        ..recent()
    };
    assert_eq!(fixture.search(&range).await.hits, all.hits[1..4]);
}

#[tokio::test]
async fn superseded_and_removed_documents_are_hidden_unless_asked_for() {
    let fixture = Fixture::new().await;
    let context = detached();
    let project = &fixture.project;
    let (older, older_rev) = fixture.create(adr("one", "One", "decision\n")).await;
    project
        .set_adr_status(&context, &older.into(), older_rev, AdrStatus::Accepted)
        .await
        .unwrap();
    let (newer, newer_rev) = fixture
        .create(NewDocument {
            supersedes: Some(older.into()),
            ..adr("two", "Two", "decision\n")
        })
        .await;
    fixture.catch_up().await;
    let visible = async || {
        let mut found = docs(&fixture.search(&text("decision")).await);
        found.sort();
        found
    };
    // A proposal has not replaced anything yet. Ids made within one millisecond have no order.
    let mut both = [older, newer];
    both.sort();
    assert_eq!(visible().await, both);

    project
        .set_adr_status(&context, &newer.into(), newer_rev, AdrStatus::Accepted)
        .await
        .unwrap();
    fixture.catch_up().await;
    assert_eq!(visible().await, [newer]);
    let page = fixture
        .search(&SearchQuery {
            include_superseded: true,
            ..text("decision")
        })
        .await;
    let hit = page.hits.iter().find(|hit| hit.doc == older).unwrap();
    assert!(hit.superseded && !hit.removed);
    assert_eq!(hit.adr_status, Some(AdrStatus::Accepted));

    let (removed, removed_rev) = fixture.create(doc("gone", "Gone", "decision\n")).await;
    project
        .remove(&context, &removed.into(), removed_rev, "wrong")
        .await
        .unwrap();
    fixture.catch_up().await;
    assert_eq!(visible().await, [newer]);
    let page = fixture
        .search(&SearchQuery {
            include_removed: true,
            ..text("decision")
        })
        .await;
    assert_eq!(page.hits.len(), 2);
    assert!(
        page.hits
            .iter()
            .any(|hit| hit.doc == removed && hit.removed)
    );

    project.restore(&context, removed, None).await.unwrap();
    fixture.catch_up().await;
    assert!(visible().await.contains(&removed));
}

#[tokio::test]
async fn renames_reach_every_hit() {
    let fixture = Fixture::new().await;
    let context = detached();
    let project = &fixture.project;
    let (page_doc, rev) = fixture
        .create(tagged(doc("walrus", "Page", "first body\n"), &["oldtag"]))
        .await;
    let (journal, first) = fixture.append(&context, note("otter", "one\n", &[])).await;
    fixture.append(&context, note("otter", "two\n", &[])).await;
    fixture.catch_up().await;
    assert_eq!(fixture.search(&text("otter")).await.hits.len(), 2);

    project
        .revise(
            &context,
            &page_doc.into(),
            Revise {
                slug: Some(slug("narwhal")),
                title: Some("Renamed".to_owned()),
                tags: Some(vec!["newtag".to_owned()]),
                ..revise(rev, "second body\n")
            },
        )
        .await
        .unwrap();
    let state = project.state().await;
    let latest = state.document(journal).unwrap().current;
    project
        .remove(&context, &journal.into(), latest, "for now")
        .await
        .unwrap();
    // The Slug is taken while the Journal is away, so it comes back under another.
    fixture
        .append(&context, note("otter", "usurper\n", &[]))
        .await;
    project
        .restore(&context, journal, Some(slug("beaver")))
        .await
        .unwrap();
    fixture.catch_up().await;

    // Only the latest Revision of a Document is searchable; old Slugs stay as aliases.
    assert_eq!(fixture.search(&text("first")).await.hits, []);
    assert_eq!(fixture.search(&text("oldtag")).await.hits, []);
    for word in ["second", "renamed", "narwhal", "walrus", "newtag"] {
        assert_eq!(
            docs(&fixture.search(&text(word)).await),
            [page_doc],
            "{word}"
        );
    }
    let beaver = fixture.search(&text("beaver")).await;
    assert_eq!(docs(&beaver), [journal, journal]);
    assert!(beaver.hits.iter().all(|hit| hit.slug == slug("beaver")));
    // Its title is unchanged, so the old word still finds it beside the Journal that took the
    // Slug.
    assert_eq!(fixture.search(&text("otter")).await.hits.len(), 3);
    assert_eq!(fixture.search(&text("usurper")).await.hits.len(), 1);
    assert_eq!(
        fixture.search(&text("one")).await.hits[0].journal_entry,
        Some(first)
    );
}

#[tokio::test]
async fn pages_follow_one_another_and_expire_with_the_next_entry() {
    let fixture = Fixture::new().await;
    for number in 0..7 {
        fixture
            .create(doc(&format!("page-{number}"), "Page", "common\n"))
            .await;
    }
    fixture.catch_up().await;

    for base in [recent(), text("common")] {
        let whole = fixture.search(&base).await;
        assert_eq!(whole.next_cursor, None);
        let mut query = SearchQuery { limit: 3, ..base };
        let mut seen: Vec<SearchHit> = Vec::new();
        let mut sizes = Vec::new();
        loop {
            let page = fixture.search(&query).await;
            sizes.push(page.hits.len());
            seen.extend(page.hits);
            match page.next_cursor {
                Some(next) => query.cursor = Some(next),
                None => break,
            }
        }
        assert_eq!(sizes, [3, 3, 1]);
        assert_eq!(seen, whole.hits);
    }

    let first = SearchQuery {
        limit: 3,
        ..recent()
    };
    let cursor = fixture.search(&first).await.next_cursor;
    fixture.create(doc("late", "Late", "common\n")).await;
    fixture.catch_up().await;
    let stale = SearchQuery { cursor, ..first };
    assert!(matches!(
        fixture.index.search(&stale).await,
        Err(IndexError::InvalidQuery(_))
    ));
    for bad in [
        SearchQuery {
            cursor: Some("nonsense".to_owned()),
            ..recent()
        },
        SearchQuery::default(),
    ] {
        assert!(matches!(
            fixture.index.search(&bad).await,
            Err(IndexError::InvalidQuery(_))
        ));
    }
}

#[tokio::test]
async fn references_are_found_by_exact_path() {
    let fixture = Fixture::new().await;
    let repo = GitRepo::new();
    let context = repo.context();
    let project = &fixture.project;
    let auth = made(
        &project
            .create(
                &context,
                doc("auth", "Auth", "See [login](repo:src/auth.rs#L1).\n"),
            )
            .await
            .unwrap(),
    );
    let nested = made(
        &project
            .create(
                &context,
                doc("nested", "Nested", "See [dir](repo:src/nested/).\n"),
            )
            .await
            .unwrap(),
    );
    let (journal, mentioning) = fixture
        .append(
            &context,
            note("work", "Touched [it](repo:src/auth.rs).\n", &[]),
        )
        .await;
    fixture.catch_up().await;

    let referencing = async |path: &str| fixture.index.referencing(path).await.unwrap();
    let searched = async |path: &str| {
        fixture
            .search(&SearchQuery {
                references_path: Some(path.to_owned()),
                ..recent()
            })
            .await
    };
    let mut both = vec![auth.0, journal];
    both.sort();
    assert_eq!(referencing("src/auth.rs").await, both);
    assert_eq!(referencing("src/nested").await, [nested.0]);
    for other in ["src", "src/auth", "auth.rs", "src/nested/mod.rs"] {
        assert_eq!(referencing(other).await, [], "{other}");
    }
    let page = searched("src/auth.rs").await;
    assert_eq!(page.hits.len(), 2);
    assert!(
        page.hits
            .iter()
            .all(|hit| hit.pins.iter().any(|pin| pin.path == "src/auth.rs"))
    );

    // A Journal's current Revision is its latest Entry, but each Entry keeps its own Pins.
    fixture
        .append(&context, note("work", "Nothing to point at.\n", &[]))
        .await;
    project
        .revise(
            &context,
            &auth.0.into(),
            revise(auth.1, "No links any more.\n"),
        )
        .await
        .unwrap();
    fixture.catch_up().await;
    assert_eq!(referencing("src/auth.rs").await, []);
    let page = searched("src/auth.rs").await;
    assert_eq!(page.hits.len(), 1);
    assert_eq!(page.hits[0].journal_entry, Some(mentioning));

    project
        .remove(&context, &nested.0.into(), nested.1, "moved")
        .await
        .unwrap();
    fixture.catch_up().await;
    assert_eq!(referencing("src/nested").await, []);
    assert_eq!(searched("src/nested").await.hits, []);
}

#[tokio::test]
async fn batches_and_increments_give_the_same_index() {
    let fixture = Fixture::new().await;
    history(&fixture).await;
    let head = fixture.head().await;

    let done = fixture.catch_up().await;
    assert_eq!(
        done,
        CatchUp {
            as_of: Some(head),
            applied: head.0,
            may_be_behind: false
        }
    );
    let expected = snapshot(&fixture.index).await;
    let again = fixture.catch_up().await;
    assert_eq!(again, CatchUp { applied: 0, ..done });
    assert_eq!(snapshot(&fixture.index).await, expected);

    for size in 1..=4 {
        let index = fixture
            .open(&format!("batch-{size}.db"))
            .await
            .with_batch_size(NonZeroUsize::new(size).unwrap());
        assert_eq!(fixture.catch_up_into(&index).await, done);
        assert_eq!(snapshot(&index).await, expected, "batches of {size}");
    }
}

#[tokio::test]
async fn a_state_behind_the_index_changes_nothing() {
    let fixture = Fixture::new().await;
    fixture.create(doc("one", "One", "words\n")).await;
    let earlier = fixture.project.state().await;
    fixture.create(doc("two", "Two", "words\n")).await;

    // An Index never runs ahead of the state it is given.
    let partial = fixture
        .index
        .catch_up(fixture.store.as_ref(), &earlier)
        .await
        .unwrap();
    assert_eq!((partial.as_of, partial.applied), (earlier.head(), 1));
    assert_eq!(titles(&fixture.search(&recent()).await), ["One"]);

    fixture.catch_up().await;
    let late = fixture
        .index
        .catch_up(fixture.store.as_ref(), &earlier)
        .await
        .unwrap();
    assert_eq!((late.as_of, late.applied), (Some(Seq(2)), 0));
    assert_eq!(titles(&fixture.search(&recent()).await), ["Two", "One"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn processes_sharing_a_file_apply_each_entry_once() {
    let fixture = Fixture::new().await;
    for _ in 0..4 {
        fixture
            .append(&detached(), note("busy", "tick\n", &[]))
            .await;
    }
    history(&fixture).await;
    for number in 0..40 {
        fixture
            .append(&detached(), note("busy", &format!("tick {number}\n"), &[]))
            .await;
    }
    let state = Arc::new(fixture.project.state().await);
    let head = state.head().unwrap();

    // Opening a database that does not exist yet is the part that needs retrying.
    let opened: Vec<_> = (0..6)
        .map(|_| tokio::spawn(SqliteIndex::open(fixture.path("shared.db"), id())))
        .collect();
    let mut workers = Vec::new();
    for task in opened {
        let index = task.await.unwrap().unwrap();
        let index = index.with_batch_size(NonZeroUsize::new(3).unwrap());
        let (store, state) = (fixture.store.clone(), state.clone());
        workers.push(tokio::spawn(async move {
            let mut applied = 0;
            loop {
                let done = index.catch_up(store.as_ref(), &state).await.unwrap();
                applied += done.applied;
                if !done.may_be_behind {
                    return (applied, done.as_of, index);
                }
            }
        }));
    }
    let mut total = 0;
    let mut last = None;
    for worker in workers {
        let (applied, as_of, index) = worker.await.unwrap();
        assert_eq!(as_of, Some(head));
        total += applied;
        last = Some(index);
    }
    assert_eq!(total, head.0);

    fixture.catch_up().await;
    assert_eq!(
        snapshot(&last.unwrap()).await,
        snapshot(&fixture.index).await
    );
}

#[tokio::test]
async fn a_held_write_lock_leaves_results_behind() {
    let fixture = Fixture::new().await;
    fixture.create(doc("one", "One", "words\n")).await;
    fixture.catch_up().await;
    fixture.create(doc("two", "Two", "words\n")).await;

    let other = Connection::open(fixture.path("index.db")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let blocked = fixture.catch_up().await;
    assert_eq!(
        blocked,
        CatchUp {
            as_of: Some(Seq(1)),
            applied: 0,
            may_be_behind: true
        }
    );
    let page = fixture.search(&text("words")).await;
    assert_eq!((titles(&page), page.may_be_behind), (vec!["One"], true));
    // Opening needs no lock once the tables exist.
    let second = fixture.open("index.db").await;
    assert_eq!(second.search(&recent()).await.unwrap().hits.len(), 1);
    assert!(matches!(
        second.rebuild().await,
        Err(IndexError::Database(_))
    ));
    other.execute_batch("ROLLBACK").unwrap();

    let done = fixture.catch_up().await;
    assert_eq!((done.applied, done.may_be_behind), (1, false));
    assert!(!fixture.search(&recent()).await.may_be_behind);
}

#[tokio::test]
async fn rebuilding_gives_the_same_results() {
    let fixture = Fixture::new().await;
    history(&fixture).await;
    fixture.catch_up().await;
    let expected = snapshot(&fixture.index).await;

    fixture.index.rebuild().await.unwrap();
    let empty = fixture.search(&recent()).await;
    assert_eq!((empty.hits, empty.as_of), (Vec::new(), None));

    fixture.catch_up().await;
    assert_eq!(snapshot(&fixture.index).await, expected);
}

#[tokio::test]
async fn another_schema_version_is_rebuilt() {
    let fixture = Fixture::new().await;
    history(&fixture).await;
    fixture.catch_up().await;
    let expected = snapshot(&fixture.index).await;

    let other = Connection::open(fixture.path("index.db")).unwrap();
    other
        .execute_batch(
            "CREATE TABLE leftover (x); CREATE VIRTUAL TABLE old_text USING fts5 (x);
             PRAGMA user_version = 999;",
        )
        .unwrap();
    // A process still running against the rebuilt file must not write its own shape into it.
    fixture.create(doc("more", "More", "words\n")).await;
    let state = fixture.project.state().await;
    assert!(matches!(
        fixture.index.catch_up(fixture.store.as_ref(), &state).await,
        Err(IndexError::Database(_))
    ));
    assert!(fixture.search(&recent()).await.may_be_behind);

    let reopened = fixture.open("index.db").await;
    assert_eq!(reopened.search(&recent()).await.unwrap().as_of, None);
    let leftovers: i64 = other
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name LIKE 'leftover%' OR name LIKE 'old_%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(leftovers, 0);
    fixture.catch_up_into(&reopened).await;
    let rebuilt = snapshot(&reopened).await;
    assert_eq!(rebuilt[0].hits.len(), expected[0].hits.len() + 1);
    assert_eq!(rebuilt[0].hits[1..], expected[0].hits);
}

#[tokio::test]
async fn a_file_that_is_no_database_is_reported() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("index.db");
    std::fs::write(&path, "THISISAVERYLONGANDVERYOBVIOUSTESTVALUE".repeat(100)).unwrap();
    assert!(matches!(
        SqliteIndex::open(path, id()).await,
        Err(IndexError::Corrupt(_))
    ));
}

const SECRET: &str = "THISISAVERYLONGANDVERYOBVIOUSTESTVALUE";

/// The database and its write-ahead log, as bytes: purged text is in neither.
fn on_disk(fixture: &Fixture, name: &str, text: &str) -> bool {
    // FTS5 stores terms in lowercase.
    let wanted = [text.to_owned(), text.to_lowercase()];
    ["", "-wal"].iter().any(|suffix| {
        let bytes = std::fs::read(fixture.path(&format!("{name}{suffix}"))).unwrap_or_default();
        wanted.iter().any(|text| {
            bytes
                .windows(text.len())
                .any(|found| found == text.as_bytes())
        })
    })
}

/// A history holding the secret in an earlier Revision of a Doc, in a Journal Entry, and in
/// the current Revision of an accepted ADR; then the three, and what to erase.
async fn leaked(fixture: &Fixture) -> [(DocId, RevId); 3] {
    let context = detached();
    let project = &fixture.project;
    let first = fixture
        .create(doc("keys", "Keys", &format!("{SECRET} old\n")))
        .await;
    project
        .revise(&context, &first.0.into(), revise(first.1, "rotated\n"))
        .await
        .unwrap();
    fixture
        .append(&context, note("work", "Harmless.\n", &[]))
        .await;
    let entry = fixture
        .append(&context, note("work", &format!("{SECRET} pasted\n"), &[]))
        .await;
    let frozen = fixture
        .create(adr(
            "vault",
            "Vault",
            &format!("{SECRET} in [auth](repo:src/auth.rs)\n"),
        ))
        .await;
    project
        .set_adr_status(&context, &frozen.0.into(), frozen.1, AdrStatus::Accepted)
        .await
        .unwrap();
    [first, entry, frozen]
}

async fn erase(fixture: &Fixture, targets: &[(DocId, RevId)]) {
    for &(doc, rev) in targets {
        let done = fixture
            .project
            .erase(&detached(), &doc.into(), rev, None)
            .await
            .unwrap();
        assert!(done.warnings.is_empty(), "{:?}", done.warnings);
    }
}

async fn purged(fixture: &Fixture, index: &SqliteIndex, name: &str, targets: &[(DocId, RevId)]) {
    let [_, entry, frozen] = targets else {
        panic!("three targets");
    };
    assert_eq!(index.search(&text(SECRET)).await.unwrap().hits, []);
    assert_eq!(index.search(&text("pasted")).await.unwrap().hits, []);
    assert_eq!(index.referencing("src/auth.rs").await.unwrap(), []);
    let all = index.search(&recent()).await.unwrap();
    assert!(
        all.hits
            .iter()
            .all(|hit| hit.journal_entry != Some(entry.1))
    );
    assert_eq!(all.hits.len(), 3, "{:?}", titles(&all));
    let named = index.search(&text("vault")).await.unwrap();
    assert_eq!(docs(&named), [frozen.0]);
    assert!(named.hits[0].snippet.is_empty() && named.hits[0].pins.is_empty());
    assert!(!on_disk(fixture, name, SECRET));
}

#[tokio::test]
async fn catching_up_with_an_erasure_purges_the_text() {
    let fixture = Fixture::new().await;
    let targets = leaked(&fixture).await;
    fixture.catch_up().await;
    assert_eq!(fixture.search(&text(SECRET)).await.hits.len(), 2);
    assert!(on_disk(&fixture, "index.db", SECRET));

    erase(&fixture, &targets).await;
    fixture.catch_up().await;
    purged(&fixture, &fixture.index, "index.db", &targets).await;
}

#[tokio::test]
async fn an_index_built_after_an_erasure_never_asks_for_the_content() {
    let fixture = Fixture::new().await;
    let targets = leaked(&fixture).await;
    erase(&fixture, &targets).await;
    // One entry per transaction, so the Revisions are met before the entries erasing them.
    let index = fixture
        .open("later.db")
        .await
        .with_batch_size(NonZeroUsize::MIN);
    fixture.catch_up_into(&index).await;
    purged(&fixture, &index, "later.db", &targets).await;
}

#[tokio::test]
async fn a_catch_up_from_a_state_older_than_an_erasure_copes() {
    let fixture = Fixture::new().await;
    let targets = leaked(&fixture).await;
    let before = fixture.project.state().await;
    erase(&fixture, &targets).await;
    fixture
        .index
        .catch_up(fixture.store.as_ref(), &before)
        .await
        .unwrap();
    assert_eq!(fixture.search(&text(SECRET)).await.hits, []);
    fixture.catch_up().await;
    purged(&fixture, &fixture.index, "index.db", &targets).await;
}
