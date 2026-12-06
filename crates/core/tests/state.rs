//! The commit rule, exercised on the pure projection.

mod common;

use jiff::Timestamp;
use mcp_docs_core::change::{Change, NewJournal, RevisionEnvelope};
use mcp_docs_core::document::{AdrStatus, Kind, Slug};
use mcp_docs_core::state::{ProjectState, Rejection, ReplayError};
use mcp_docs_core::store::{DocId, ENTRY_FORMAT, Entry, RevId, Seq};
use ulid::Ulid;

fn slug(text: &str) -> Slug {
    Slug::new(text).unwrap()
}

fn entry(seq: u64, change: Change) -> Entry {
    Entry {
        format: ENTRY_FORMAT,
        seq: Seq(seq),
        write_id: Ulid::generate(),
        change,
        envelope: RevisionEnvelope {
            author: common::author(),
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

#[derive(Default)]
struct Log(ProjectState);

impl Log {
    fn commit(&mut self, change: Change) {
        let seq = self.0.next_seq().unwrap().0;
        self.0.apply(&entry(seq, change)).unwrap();
    }

    fn reject(&self, change: Change) -> Rejection {
        self.0.validate(&change).unwrap_err()
    }

    fn create(&mut self, kind: Kind, name: &str) -> (DocId, RevId) {
        let (doc, rev, change) = create(kind, name);
        self.commit(change);
        (doc, rev)
    }

    fn journal(&mut self, name: &str) -> (DocId, RevId) {
        let (journal, rev) = (DocId::generate(), RevId::generate());
        self.commit(append(journal, rev, Some(name), None));
        (journal, rev)
    }

    fn status(&mut self, doc: DocId, base: RevId, status: AdrStatus) {
        self.commit(Change::SetAdrStatus { doc, base, status });
    }

    fn remove(&mut self, doc: DocId, base: RevId) {
        self.commit(remove(doc, base));
    }

    fn holder(&self, kind: Kind, name: &str) -> Option<DocId> {
        self.0.by_slug(kind, &slug(name)).map(|d| d.id)
    }
}

fn create(kind: Kind, name: &str) -> (DocId, RevId, Change) {
    let (doc, rev) = (DocId::generate(), RevId::generate());
    let change = Change::Create {
        doc,
        rev,
        kind,
        slug: slug(name),
        title: name.to_owned(),
        tags: Vec::new(),
        adr_status: None,
        supersedes: None,
        aliases: Vec::new(),
    };
    (doc, rev, change)
}

fn superseding(name: &str, older: DocId) -> (DocId, RevId, Change) {
    let (doc, rev, mut change) = create(Kind::Adr, name);
    if let Change::Create { supersedes, .. } = &mut change {
        *supersedes = Some(older);
    }
    (doc, rev, change)
}

fn revise(doc: DocId, base: RevId, rename: Option<&str>) -> Change {
    Change::Revise {
        doc,
        rev: RevId::generate(),
        base,
        slug: rename.map(slug),
        title: None,
        tags: None,
    }
}

fn repin(doc: DocId, base: RevId) -> Change {
    Change::Repin {
        doc,
        rev: RevId::generate(),
        base,
    }
}

fn remove(doc: DocId, base: RevId) -> Change {
    Change::Remove {
        doc,
        base,
        reason: "obsolete".to_owned(),
    }
}

fn restore(doc: DocId, name: Option<&str>) -> Change {
    Change::Restore {
        doc,
        slug: name.map(slug),
    }
}

fn append(journal: DocId, entry: RevId, create: Option<&str>, corrects: Option<RevId>) -> Change {
    Change::AppendJournal {
        journal,
        entry,
        create_journal: create.map(|name| NewJournal {
            slug: slug(name),
            title: name.to_owned(),
        }),
        corrects,
    }
}

#[test]
fn creation_is_checked() {
    let mut log = Log::default();
    let (doc, _) = log.create(Kind::Doc, "auth");
    // The same Slug is free in another Kind.
    let (adr, _) = log.create(Kind::Adr, "auth");
    assert_eq!(
        log.0.document(adr).unwrap().adr_status,
        Some(AdrStatus::Proposed)
    );
    assert_eq!(log.0.document(doc).unwrap().adr_status, None);

    assert_eq!(
        log.reject(create(Kind::Doc, "auth").2),
        Rejection::SlugTaken {
            kind: Kind::Doc,
            slug: slug("auth"),
            by: doc
        }
    );
    assert!(matches!(
        log.reject(create(Kind::Journal, "main").2),
        Rejection::NotAllowedForKind { .. }
    ));

    let (_, _, mut with_status) = create(Kind::Doc, "other");
    if let Change::Create { adr_status, .. } = &mut with_status {
        *adr_status = Some(AdrStatus::Accepted);
    }
    assert!(matches!(
        log.reject(with_status),
        Rejection::NotAllowedForKind { .. }
    ));

    let (_, _, mut reused) = create(Kind::Doc, "other");
    if let Change::Create { doc: id, .. } = &mut reused {
        *id = doc;
    }
    assert!(matches!(
        log.reject(reused),
        Rejection::AlreadyExists { .. }
    ));

    for (bad_title, bad_tags) in [
        ("  ", vec![]),
        ("two\nlines", vec![]),
        ("t", vec![String::new()]),
    ] {
        let (_, _, mut change) = create(Kind::Doc, "other");
        if let Change::Create { title, tags, .. } = &mut change {
            *title = bad_title.to_owned();
            *tags = bad_tags;
        }
        assert!(matches!(log.reject(change), Rejection::Invalid(_)));
    }
}

#[test]
fn supersedes_must_name_a_live_adr_and_superseded_is_derived() {
    let mut log = Log::default();
    let (doc, _) = log.create(Kind::Doc, "auth");
    let (older, older_rev) = log.create(Kind::Adr, "use-mysql");
    assert!(matches!(
        log.reject(superseding("a", DocId::generate()).2),
        Rejection::NotFound { .. }
    ));
    assert!(matches!(
        log.reject(superseding("a", doc).2),
        Rejection::NotAllowedForKind { .. }
    ));

    let (newer, newer_rev, change) = superseding("use-postgres", older);
    log.commit(change);
    assert_eq!(log.0.superseded_by(older), []);
    log.status(newer, newer_rev, AdrStatus::Accepted);
    assert_eq!(log.0.superseded_by(older), [newer]);
    log.status(newer, newer_rev, AdrStatus::Deprecated);
    assert_eq!(log.0.superseded_by(older), [newer]);

    let (turned_down, rev, change) = superseding("use-sqlite", newer);
    log.commit(change);
    log.status(turned_down, rev, AdrStatus::Rejected);
    assert_eq!(log.0.superseded_by(newer), []);

    log.remove(older, older_rev);
    assert_eq!(
        log.reject(superseding("b", older).2),
        Rejection::Removed { doc: older }
    );
}

#[test]
fn revise_and_repin_need_the_current_base() {
    let mut log = Log::default();
    let (doc, first) = log.create(Kind::Doc, "auth");
    log.commit(revise(doc, first, None));
    let current = log.0.document(doc).unwrap().current;
    assert_ne!(current, first);
    for change in [
        revise(doc, first, None),
        repin(doc, first),
        remove(doc, first),
    ] {
        assert_eq!(log.reject(change), Rejection::Conflict { doc, current });
    }
    assert!(matches!(
        log.reject(revise(DocId::generate(), first, None)),
        Rejection::NotFound { .. }
    ));
    let reused = Change::Repin {
        doc,
        rev: first,
        base: current,
    };
    assert!(matches!(
        log.reject(reused),
        Rejection::AlreadyExists { .. }
    ));
    log.commit(repin(doc, current));
    assert_eq!(log.0.document(doc).unwrap().revisions.len(), 3);
}

#[test]
fn adr_status_transitions_are_a_closed_set() {
    use AdrStatus::{Accepted, Deprecated, Proposed, Rejected};
    let allowed = [
        (Proposed, Accepted),
        (Proposed, Rejected),
        (Accepted, Deprecated),
    ];
    for from in [Proposed, Accepted, Rejected, Deprecated] {
        for to in [Proposed, Accepted, Rejected, Deprecated] {
            let mut log = Log::default();
            let (doc, rev, mut change) = create(Kind::Adr, "a");
            if let Change::Create { adr_status, .. } = &mut change {
                *adr_status = Some(from);
            }
            log.commit(change);
            let set = Change::SetAdrStatus {
                doc,
                base: rev,
                status: to,
            };
            let expected = if allowed.contains(&(from, to)) {
                Ok(())
            } else {
                Err(Rejection::InvalidTransition { from, to })
            };
            assert_eq!(log.0.validate(&set), expected);
        }
    }

    let mut log = Log::default();
    let (doc, rev) = log.create(Kind::Doc, "auth");
    assert!(matches!(
        log.reject(Change::SetAdrStatus {
            doc,
            base: rev,
            status: Accepted
        }),
        Rejection::NotAllowedForKind { .. }
    ));
    let (adr, _) = log.create(Kind::Adr, "a");
    assert!(matches!(
        log.reject(Change::SetAdrStatus {
            doc: adr,
            base: rev,
            status: Accepted
        }),
        Rejection::Conflict { .. }
    ));
}

#[test]
fn only_a_proposed_adr_can_be_rewritten_or_removed() {
    for status in [AdrStatus::Accepted, AdrStatus::Rejected] {
        let mut log = Log::default();
        let (doc, rev) = log.create(Kind::Adr, "a");
        log.0.validate(&revise(doc, rev, Some("b"))).unwrap();
        log.0.validate(&remove(doc, rev)).unwrap();
        log.status(doc, rev, status);
        let frozen = Rejection::Frozen { doc, status };
        assert_eq!(log.reject(revise(doc, rev, None)), frozen);
        assert_eq!(log.reject(remove(doc, rev)), frozen);
        // Re-pinning leaves the body alone.
        log.commit(repin(doc, rev));
    }
}

#[test]
fn journals_only_grow() {
    let mut log = Log::default();
    let (journal, first) = log.journal("main");
    assert!(matches!(
        log.reject(revise(journal, first, None)),
        Rejection::NotAllowedForKind { .. }
    ));
    assert!(matches!(
        log.reject(repin(journal, first)),
        Rejection::NotAllowedForKind { .. }
    ));
    assert!(matches!(
        log.reject(Change::SetAdrStatus {
            doc: journal,
            base: first,
            status: AdrStatus::Accepted
        }),
        Rejection::NotAllowedForKind { .. }
    ));

    let next = RevId::generate();
    log.commit(append(journal, next, None, Some(first)));
    let document = log.0.document(journal).unwrap();
    assert_eq!(document.current, next);
    assert_eq!(
        document.revisions.iter().map(|r| r.rev).collect::<Vec<_>>(),
        [first, next]
    );

    let fresh = RevId::generate;
    assert!(matches!(
        log.reject(append(journal, fresh(), None, Some(fresh()))),
        Rejection::NotFound { .. }
    ));
    assert!(matches!(
        log.reject(append(journal, first, None, None)),
        Rejection::AlreadyExists { .. }
    ));
    assert!(matches!(
        log.reject(append(DocId::generate(), fresh(), None, None)),
        Rejection::NotFound { .. }
    ));
    assert!(matches!(
        log.reject(append(journal, fresh(), Some("other"), None)),
        Rejection::AlreadyExists { .. }
    ));
    assert!(matches!(
        log.reject(append(DocId::generate(), fresh(), Some("main"), None)),
        Rejection::SlugTaken { by, .. } if by == journal
    ));
    assert!(matches!(
        log.reject(append(
            DocId::generate(),
            fresh(),
            Some("other"),
            Some(first)
        )),
        Rejection::NotFound { .. }
    ));
    let (doc, _) = log.create(Kind::Doc, "auth");
    assert!(matches!(
        log.reject(append(doc, fresh(), None, None)),
        Rejection::NotAllowedForKind { .. }
    ));

    assert_eq!(
        log.reject(remove(journal, first)),
        Rejection::Conflict {
            doc: journal,
            current: next
        }
    );
    log.remove(journal, next);
    assert_eq!(
        log.reject(append(journal, fresh(), None, None)),
        Rejection::Removed { doc: journal }
    );
}

#[test]
fn renames_keep_aliases_claimed() {
    let mut log = Log::default();
    let (doc, rev) = log.create(Kind::Doc, "old");
    log.commit(revise(doc, rev, Some("new")));
    assert_eq!(log.holder(Kind::Doc, "old"), Some(doc));
    assert_eq!(log.holder(Kind::Doc, "new"), Some(doc));
    assert!(matches!(
        log.reject(create(Kind::Doc, "old").2),
        Rejection::SlugTaken { by, .. } if by == doc
    ));
    let (other, other_rev) = log.create(Kind::Doc, "other");
    assert!(matches!(
        log.reject(revise(other, other_rev, Some("old"))),
        Rejection::SlugTaken { by, .. } if by == doc
    ));

    // A Document may take its own alias back.
    let current = log.0.document(doc).unwrap().current;
    log.commit(revise(doc, current, Some("old")));
    let document = log.0.document(doc).unwrap();
    assert_eq!(document.slug, slug("old"));
    assert_eq!(document.aliases.iter().collect::<Vec<_>>(), [&slug("new")]);
}

#[test]
fn removal_frees_slugs_and_restoring_needs_a_free_one() {
    let mut log = Log::default();
    let (doc, rev) = log.create(Kind::Doc, "first");
    log.commit(revise(doc, rev, Some("second")));
    let current = log.0.document(doc).unwrap().current;
    assert_eq!(
        log.reject(restore(doc, None)),
        Rejection::NotRemoved { doc }
    );
    let blank = Change::Remove {
        doc,
        base: current,
        reason: " ".to_owned(),
    };
    assert!(matches!(log.reject(blank), Rejection::Invalid(_)));

    log.remove(doc, current);
    assert_eq!(log.holder(Kind::Doc, "first"), None);
    assert_eq!(log.holder(Kind::Doc, "second"), None);
    for change in [
        revise(doc, current, None),
        repin(doc, current),
        remove(doc, current),
    ] {
        assert_eq!(log.reject(change), Rejection::Removed { doc });
    }

    let (usurper, _) = log.create(Kind::Doc, "second");
    let (squatter, _) = log.create(Kind::Doc, "first");
    assert!(matches!(
        log.reject(restore(doc, None)),
        Rejection::RestoreSlugTaken { by, .. } if by == usurper
    ));
    log.commit(restore(doc, Some("third")));
    let document = log.0.document(doc).unwrap();
    assert_eq!(document.slug, slug("third"));
    // Both former Slugs now belong to others.
    assert!(document.aliases.is_empty());
    assert_eq!(log.holder(Kind::Doc, "second"), Some(usurper));
    assert_eq!(log.holder(Kind::Doc, "first"), Some(squatter));
}

#[test]
fn restoring_reclaims_the_slugs_still_free() {
    let mut log = Log::default();
    let (doc, rev) = log.create(Kind::Doc, "first");
    log.commit(revise(doc, rev, Some("second")));
    let current = log.0.document(doc).unwrap().current;
    log.remove(doc, current);
    log.commit(restore(doc, None));
    assert_eq!(log.holder(Kind::Doc, "first"), Some(doc));
    assert_eq!(log.holder(Kind::Doc, "second"), Some(doc));
}

#[test]
fn replay_refuses_gaps_newer_formats_and_broken_rules() {
    let mut state = ProjectState::default();
    let (_, _, first) = create(Kind::Doc, "auth");
    assert!(matches!(
        state.apply(&entry(2, first.clone())),
        Err(ReplayError::OutOfOrder { .. })
    ));
    let mut newer = entry(1, first.clone());
    newer.format = ENTRY_FORMAT + 1;
    assert_eq!(
        state.apply(&newer),
        Err(ReplayError::NewerFormat {
            seq: Seq(1),
            found: ENTRY_FORMAT + 1
        })
    );
    state.apply(&entry(1, first)).unwrap();

    let before = state.clone();
    assert!(matches!(
        state.apply(&entry(2, create(Kind::Doc, "auth").2)),
        Err(ReplayError::Invalid {
            rejection: Rejection::SlugTaken { .. },
            ..
        })
    ));
    assert!(matches!(
        state.apply(&entry(1, create(Kind::Doc, "b").2)),
        Err(ReplayError::OutOfOrder { .. })
    ));
    assert_eq!(state, before);
}

#[test]
fn a_checkpoint_restores_the_state_and_its_slug_index() {
    let mut log = Log::default();
    let (doc, rev) = log.create(Kind::Doc, "first");
    log.commit(revise(doc, rev, Some("second")));
    let (gone, gone_rev) = log.create(Kind::Doc, "gone");
    log.remove(gone, gone_rev);
    log.journal("main");

    let bytes = log.0.to_checkpoint().unwrap();
    let loaded = ProjectState::from_checkpoint(&bytes).unwrap();
    assert_eq!(loaded, log.0);
    assert_eq!(loaded.to_checkpoint().unwrap(), bytes);
    assert!(ProjectState::from_checkpoint(&bytes[..bytes.len() / 2]).is_err());
    assert!(ProjectState::from_checkpoint(b"not zstd").is_err());
}

fn erased(doc: DocId, rev: RevId) -> Change {
    Change::Erased {
        doc,
        rev,
        reason: None,
    }
}

#[test]
fn erasure_spares_only_what_a_document_could_still_replace() {
    let mut log = Log::default();
    let (doc, first) = log.create(Kind::Doc, "doc");
    assert!(matches!(
        log.reject(erased(doc, first)),
        Rejection::EraseCurrent { removed: false, .. }
    ));
    assert!(matches!(
        log.reject(erased(doc, RevId::generate())),
        Rejection::NotFound { .. }
    ));
    log.commit(revise(doc, first, None));
    log.commit(erased(doc, first));
    let seq = log.0.head().unwrap();
    assert_eq!(
        log.reject(erased(doc, first)),
        Rejection::Erased {
            doc,
            rev: first,
            seq
        }
    );
    let current = log.0.document(doc).unwrap().current;
    assert_ne!(current, first);

    // An ADR can be rewritten while proposed, and never after.
    let (adr, body) = log.create(Kind::Adr, "adr");
    assert!(matches!(
        log.reject(erased(adr, body)),
        Rejection::EraseCurrent { .. }
    ));
    log.status(adr, body, AdrStatus::Rejected);
    log.commit(erased(adr, body));
    assert_eq!(log.0.document(adr).unwrap().current, body);
    assert!(matches!(
        log.reject(repin(adr, body)),
        Rejection::Erased { .. }
    ));

    // Journal Entries go one at a time, the latest too, and the Journal takes more.
    let (journal, entry) = log.journal("notes");
    log.commit(erased(journal, entry));
    let next = RevId::generate();
    log.commit(append(journal, next, None, Some(entry)));
    log.remove(journal, next);
    log.commit(erased(journal, next));
    assert!(log.0.document(journal).unwrap().removed.is_some());

    let restored = ProjectState::from_checkpoint(&log.0.to_checkpoint().unwrap()).unwrap();
    assert_eq!(restored, log.0);
    assert!(restored.document(journal).unwrap().erased(entry).is_some());
}
