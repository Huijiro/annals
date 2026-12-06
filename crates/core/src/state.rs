//! The state of a Project, replayed from its Change Log, and the commit rule that guards it
//! (spec §3, §5, ADR 0006).

use std::collections::{BTreeMap, BTreeSet};

use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::change::Change;
use crate::document::{AdrStatus, DocRef, Kind, Slug};
use crate::reference::Pin;
use crate::revision::DocumentFrontmatter;
use crate::store::{DocId, ENTRY_FORMAT, Entry, RevId, Seq, StoreId};

/// Why a change does not hold against the current state.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Rejection {
    #[error(
        "Document {doc} has changed since your base: its current Revision is {current}. Read it, \
         reapply your change, and retry with that base"
    )]
    Conflict { doc: DocId, current: RevId },
    #[error(
        "the Slug {kind}/{slug} belongs to Document {by}. Choose another Slug, or revise that \
         Document"
    )]
    SlugTaken { kind: Kind, slug: Slug, by: DocId },
    #[error(
        "an ADR cannot move from {from} to {to}. Proposed ADRs can be accepted or rejected, and \
         accepted ones deprecated"
    )]
    InvalidTransition { from: AdrStatus, to: AdrStatus },
    #[error(
        "ADR {doc} is {status}, so it can no longer be rewritten or removed. Create a new ADR that \
         supersedes it, or deprecate it if it is accepted"
    )]
    Frozen { doc: DocId, status: AdrStatus },
    #[error("{what} was not found. Search for it, or check the id or Slug")]
    NotFound { what: String },
    #[error("a {kind} does not allow this: {hint}")]
    NotAllowedForKind { kind: Kind, hint: &'static str },
    #[error("Document {doc} has been removed. Restore it first")]
    Removed { doc: DocId },
    #[error("Document {doc} is not removed, so there is nothing to restore")]
    NotRemoved { doc: DocId },
    #[error(
        "Document {doc} cannot come back as {kind}/{slug}: Document {by} has taken that Slug \
         since. Restore it under a new one, by giving `slug` (`mcp-docs restore {doc} --slug \
         <new>`)"
    )]
    RestoreSlugTaken {
        doc: DocId,
        kind: Kind,
        slug: Slug,
        by: DocId,
    },
    #[error(
        "Revision {rev} of Document {doc} was erased in Change Log entry {seq}, so its content \
         is gone. `history` lists the Revisions that remain"
    )]
    Erased { doc: DocId, rev: RevId, seq: Seq },
    #[error(
        "Revision {rev} is what Document {doc} says now, so it cannot be erased yet. {}Revise \
         the Document without the content to be destroyed, then erase this Revision, and any \
         earlier one that holds it",
        if *removed { "Restore the Document first. " } else { "" }
    )]
    EraseCurrent {
        doc: DocId,
        rev: RevId,
        removed: bool,
    },
    #[error("{what} already exists. Generate a new id and retry")]
    AlreadyExists { what: String },
    #[error("{0}")]
    Invalid(String),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReplayError {
    #[error(
        "Change Log entry {seq} has format {found}, but this mcp-docs only understands up to \
         {ENTRY_FORMAT}. Upgrade mcp-docs"
    )]
    NewerFormat { seq: Seq, found: u32 },
    #[error("Change Log entry {seq} moved the Project to Store {to}")]
    Moved { seq: Seq, to: StoreId },
    #[error(
        "cannot replay Change Log entry {found} after {}: entries are numbered densely",
        head_text(*head)
    )]
    OutOfOrder { head: Option<Seq>, found: Seq },
    #[error(
        "Change Log entry {seq} breaks the commit rule ({rejection}), so replay stops there. \
         Upgrade mcp-docs, or check the Store for damage"
    )]
    Invalid { seq: Seq, rejection: Rejection },
}

fn head_text(head: Option<Seq>) -> String {
    head.map_or_else(
        || "the start of the log".to_owned(),
        |seq| format!("entry {seq}"),
    )
}

#[derive(Debug, thiserror::Error)]
pub enum CheckpointError {
    #[error("cannot compress or decompress the Checkpoint: {0}")]
    Compression(#[from] std::io::Error),
    #[error("cannot encode or decode the Checkpoint: {0}")]
    Json(#[from] serde_json::Error),
    #[error("the Checkpoint is inconsistent: {0}")]
    Invalid(String),
}

/// A Revision and the entry that committed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevisionRecord {
    pub rev: RevId,
    pub seq: Seq,
    /// The entry that erased its content, if one has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub erased: Option<Seq>,
}

impl RevisionRecord {
    fn new(rev: RevId, seq: Seq) -> Self {
        Self {
            rev,
            seq,
            erased: None,
        }
    }
}

/// Everything known about a Document without reading a body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    pub id: DocId,
    pub kind: Kind,
    pub slug: Slug,
    /// Former Slugs.
    pub aliases: BTreeSet<Slug>,
    pub title: String,
    pub tags: Vec<String>,
    pub adr_status: Option<AdrStatus>,
    pub supersedes: Option<DocId>,
    /// The reason given, while the Document is removed.
    pub removed: Option<String>,
    /// The latest Revision; for a Journal, its latest Entry.
    pub current: RevId,
    /// Oldest first. For a Journal these are its Entries.
    pub revisions: Vec<RevisionRecord>,
    /// Every Change Log entry about this Document, oldest first.
    pub entries: Vec<Seq>,
    /// The Pins of the current Revision; none once it is erased.
    pub pins: Vec<Pin>,
}

impl Document {
    pub fn frontmatter(&self) -> DocumentFrontmatter {
        DocumentFrontmatter {
            id: self.id,
            kind: self.kind,
            title: self.title.clone(),
            slug: self.slug.clone(),
            tags: self.tags.clone(),
            status: self.adr_status,
            supersedes: self.supersedes,
        }
    }

    pub fn revision(&self, rev: RevId) -> Option<RevisionRecord> {
        self.revisions
            .iter()
            .copied()
            .find(|record| record.rev == rev)
    }

    /// The entry that erased the Revision, if it has been erased.
    pub fn erased(&self, rev: RevId) -> Option<Seq> {
        self.revision(rev)?.erased
    }

    /// Whether a new Revision can still replace what the Document says: Journals only grow,
    /// and an ADR is frozen once it is no longer proposed.
    fn can_be_rewritten(&self) -> bool {
        self.kind != Kind::Journal && require_proposed(self).is_ok()
    }

    /// Its current Slug and its former ones.
    pub fn slugs(&self) -> impl Iterator<Item = &Slug> {
        std::iter::once(&self.slug).chain(&self.aliases)
    }

    fn commit(&mut self, rev: RevId, seq: Seq, pins: &[Pin]) {
        self.current = rev;
        self.revisions.push(RevisionRecord::new(rev, seq));
        self.pins = pins.to_vec();
    }

    fn rename(&mut self, slug: Slug) {
        if slug != self.slug {
            self.aliases.remove(&slug);
            self.aliases.insert(std::mem::replace(&mut self.slug, slug));
        }
    }
}

/// A deterministic projection of the Change Log. It is also the content of a Checkpoint, so it
/// never holds a body (ADR 0008).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectState {
    head: Option<Seq>,
    documents: BTreeMap<DocId, Document>,
    /// Current Slugs and aliases of the Documents that are not removed. Derived.
    slugs: BTreeMap<(Kind, Slug), DocId>,
}

/// What a Checkpoint holds: the state without what can be derived from it.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint<D> {
    format: u32,
    seq: Option<Seq>,
    documents: D,
}

impl ProjectState {
    /// The last entry replayed.
    pub fn head(&self) -> Option<Seq> {
        self.head
    }

    /// The number the next entry must have, or `None` if the log is full.
    pub fn next_seq(&self) -> Option<Seq> {
        match self.head {
            None => Some(Seq::FIRST),
            Some(head) => head.next(),
        }
    }

    pub fn documents(&self) -> impl Iterator<Item = &Document> {
        self.documents.values()
    }

    /// Looks a Document up by id, removed or not.
    pub fn document(&self, id: DocId) -> Option<&Document> {
        self.documents.get(&id)
    }

    /// The Document that holds the Slug, as its current one or an alias.
    pub fn by_slug(&self, kind: Kind, slug: &Slug) -> Option<&Document> {
        self.document(*self.slugs.get(&(kind, slug.clone()))?)
    }

    pub fn resolve(&self, target: &DocRef) -> Result<&Document, Rejection> {
        match target {
            DocRef::Id(id) => self.document(*id),
            DocRef::Slug(kind, slug) => self.by_slug(*kind, slug),
        }
        .ok_or_else(|| Rejection::NotFound {
            what: format!("Document {target}"),
        })
    }

    /// The ADRs that replace this one. A proposal has not replaced anything yet, and a rejected
    /// or removed ADR never did.
    pub fn superseded_by(&self, doc: DocId) -> Vec<DocId> {
        self.documents()
            .filter(|newer| {
                newer.supersedes == Some(doc)
                    && newer.removed.is_none()
                    && matches!(
                        newer.adr_status,
                        Some(AdrStatus::Accepted | AdrStatus::Deprecated)
                    )
            })
            .map(|newer| newer.id)
            .collect()
    }

    /// The commit rule: whether `change` may be the next entry.
    pub fn validate(&self, change: &Change) -> Result<(), Rejection> {
        match change {
            Change::Create {
                doc,
                kind,
                slug,
                title,
                tags,
                adr_status,
                supersedes,
                aliases,
                rev: _,
            } => {
                if *kind == Kind::Journal {
                    return Err(Rejection::NotAllowedForKind {
                        kind: *kind,
                        hint: "append a Journal Entry, which creates the Journal",
                    });
                }
                if *kind != Kind::Adr && (adr_status.is_some() || supersedes.is_some()) {
                    return Err(Rejection::NotAllowedForKind {
                        kind: *kind,
                        hint: "only ADRs have a status or supersede another",
                    });
                }
                self.unused_id(*doc)?;
                check_text("title", title)?;
                check_tags(tags)?;
                self.free_slug(*kind, slug, *doc)?;
                for (index, alias) in aliases.iter().enumerate() {
                    if alias == slug || aliases[..index].contains(alias) {
                        return Err(Rejection::Invalid(format!(
                            "the alias {alias} is given twice, or is the Slug. Give each once"
                        )));
                    }
                    self.free_slug(*kind, alias, *doc)?;
                }
                if let Some(older) = supersedes {
                    let older = self.live(*older)?;
                    if older.kind != Kind::Adr {
                        return Err(Rejection::NotAllowedForKind {
                            kind: older.kind,
                            hint: "supersedes must name an ADR",
                        });
                    }
                }
                Ok(())
            }
            Change::Revise {
                doc,
                rev,
                base,
                slug,
                title,
                tags,
            } => {
                let document = self.live(*doc)?;
                if document.kind == Kind::Journal {
                    return Err(Rejection::NotAllowedForKind {
                        kind: document.kind,
                        hint: "Journal Entries cannot be edited; append a correction instead",
                    });
                }
                require_proposed(document)?;
                require_base(document, *base)?;
                unused_revision(document, *rev)?;
                if let Some(title) = title {
                    check_text("title", title)?;
                }
                if let Some(tags) = tags {
                    check_tags(tags)?;
                }
                match slug {
                    Some(slug) => self.free_slug(document.kind, slug, *doc),
                    None => Ok(()),
                }
            }
            Change::Repin { doc, rev, base } => {
                let document = self.live(*doc)?;
                if document.kind == Kind::Journal {
                    return Err(Rejection::NotAllowedForKind {
                        kind: document.kind,
                        hint: "Journal Entries are never repinned",
                    });
                }
                require_base(document, *base)?;
                // A Re-pin copies the body, which would bring erased content back.
                require_content(document, *base)?;
                unused_revision(document, *rev)
            }
            Change::SetAdrStatus { doc, base, status } => {
                let document = self.live(*doc)?;
                let Some(from) = document.adr_status else {
                    return Err(Rejection::NotAllowedForKind {
                        kind: document.kind,
                        hint: "only ADRs have a status",
                    });
                };
                require_base(document, *base)?;
                if from.can_become(*status) {
                    Ok(())
                } else {
                    Err(Rejection::InvalidTransition { from, to: *status })
                }
            }
            Change::AppendJournal {
                journal,
                entry: _,
                create_journal: Some(new),
                corrects,
            } => {
                self.unused_id(*journal)?;
                check_text("title", &new.title)?;
                self.free_slug(Kind::Journal, &new.slug, *journal)?;
                match corrects {
                    Some(corrected) => Err(no_such_entry(*corrected)),
                    None => Ok(()),
                }
            }
            Change::AppendJournal {
                journal,
                entry,
                create_journal: None,
                corrects,
            } => {
                let document = self.live(*journal)?;
                if document.kind != Kind::Journal {
                    return Err(Rejection::NotAllowedForKind {
                        kind: document.kind,
                        hint: "only Journals take entries; revise this Document instead",
                    });
                }
                unused_revision(document, *entry)?;
                match corrects {
                    Some(corrected) if document.revision(*corrected).is_none() => {
                        Err(no_such_entry(*corrected))
                    }
                    _ => Ok(()),
                }
            }
            Change::Remove { doc, base, reason } => {
                let document = self.live(*doc)?;
                require_proposed(document)?;
                require_base(document, *base)?;
                check_text("reason", reason)
            }
            Change::Restore { doc, slug } => {
                let document = self.existing(*doc)?;
                if document.removed.is_none() {
                    return Err(Rejection::NotRemoved { doc: *doc });
                }
                let slug = slug.as_ref().unwrap_or(&document.slug);
                match self.slugs.get(&(document.kind, slug.clone())) {
                    Some(&by) if by != *doc => Err(Rejection::RestoreSlugTaken {
                        doc: *doc,
                        kind: document.kind,
                        slug: slug.clone(),
                        by,
                    }),
                    _ => Ok(()),
                }
            }
            // Removed Documents too: destroying content must not first bring it back to view.
            Change::Erased { doc, rev, reason } => {
                let document = self.existing(*doc)?;
                if document.revision(*rev).is_none() {
                    return Err(Rejection::NotFound {
                        what: format!("Revision {rev} of Document {doc}"),
                    });
                }
                require_content(document, *rev)?;
                if document.current == *rev && document.can_be_rewritten() {
                    return Err(Rejection::EraseCurrent {
                        doc: *doc,
                        rev: *rev,
                        removed: document.removed.is_some(),
                    });
                }
                reason
                    .as_deref()
                    .map_or(Ok(()), |reason| check_text("reason", reason))
            }
            // Whether the other Store holds everything is for the move to establish.
            Change::Moved { .. } => Ok(()),
        }
    }

    /// Replays the next entry. The commit rule is checked again, so a log that breaks it halts
    /// replay instead of being half applied.
    pub fn apply(&mut self, entry: &Entry) -> Result<(), ReplayError> {
        let seq = entry.seq;
        if entry.format > ENTRY_FORMAT {
            return Err(ReplayError::NewerFormat {
                seq,
                found: entry.format,
            });
        }
        if self.next_seq() != Some(seq) {
            return Err(ReplayError::OutOfOrder {
                head: self.head,
                found: seq,
            });
        }
        // Not replayed: the state stays as of the entry before, like any other halt.
        if let Change::Moved { to } = entry.change {
            return Err(ReplayError::Moved { seq, to });
        }
        let invalid = |rejection| ReplayError::Invalid { seq, rejection };
        self.validate(&entry.change).map_err(invalid)?;
        let pins = &entry.envelope.pins;
        match &entry.change {
            Change::Create {
                doc,
                rev,
                kind,
                slug,
                title,
                tags,
                adr_status,
                supersedes,
                aliases,
            } => {
                let adr_status =
                    (*kind == Kind::Adr).then(|| adr_status.unwrap_or(AdrStatus::Proposed));
                self.insert(Document {
                    id: *doc,
                    kind: *kind,
                    slug: slug.clone(),
                    aliases: aliases.iter().cloned().collect(),
                    title: title.clone(),
                    tags: tags.clone(),
                    adr_status,
                    supersedes: *supersedes,
                    removed: None,
                    current: *rev,
                    revisions: vec![RevisionRecord::new(*rev, seq)],
                    entries: Vec::new(),
                    pins: pins.clone(),
                });
            }
            Change::AppendJournal {
                journal,
                entry: rev,
                create_journal: Some(new),
                ..
            } => self.insert(Document {
                id: *journal,
                kind: Kind::Journal,
                slug: new.slug.clone(),
                aliases: BTreeSet::new(),
                title: new.title.clone(),
                tags: Vec::new(),
                adr_status: None,
                supersedes: None,
                removed: None,
                current: *rev,
                revisions: vec![RevisionRecord::new(*rev, seq)],
                entries: Vec::new(),
                pins: pins.clone(),
            }),
            Change::AppendJournal {
                journal,
                entry: rev,
                create_journal: None,
                ..
            } => self.edit(*journal, |document| document.commit(*rev, seq, pins)),
            Change::Revise {
                doc,
                rev,
                slug,
                title,
                tags,
                ..
            } => self.edit(*doc, |document| {
                if let Some(slug) = slug {
                    document.rename(slug.clone());
                }
                if let Some(title) = title {
                    document.title.clone_from(title);
                }
                if let Some(tags) = tags {
                    document.tags.clone_from(tags);
                }
                document.commit(*rev, seq, pins);
            }),
            Change::Repin { doc, rev, .. } => {
                self.edit(*doc, |document| document.commit(*rev, seq, pins));
            }
            Change::SetAdrStatus { doc, status, .. } => {
                self.edit(*doc, |document| document.adr_status = Some(*status));
            }
            Change::Remove { doc, reason, .. } => {
                self.edit(*doc, |document| document.removed = Some(reason.clone()));
            }
            Change::Restore { doc, slug } => {
                let taken: BTreeSet<Slug> = self.document(*doc).map_or_else(BTreeSet::new, |d| {
                    d.slugs()
                        .filter(|s| self.slugs.contains_key(&(d.kind, (*s).clone())))
                        .cloned()
                        .collect()
                });
                self.edit(*doc, |document| {
                    document.removed = None;
                    if let Some(slug) = slug {
                        document.rename(slug.clone());
                    }
                    // Slugs claimed by others while this one was removed are gone for good.
                    document.aliases.retain(|alias| !taken.contains(alias));
                });
            }
            Change::Erased { doc, rev, .. } => self.edit(*doc, |document| {
                for record in &mut document.revisions {
                    if record.rev == *rev {
                        record.erased = Some(seq);
                    }
                }
                // Nothing is left that references the repository.
                if document.current == *rev {
                    document.pins.clear();
                }
            }),
            Change::Moved { to } => return Err(ReplayError::Moved { seq, to: *to }),
        }
        if let Some(document) = entry
            .change
            .doc()
            .and_then(|doc| self.documents.get_mut(&doc))
        {
            document.entries.push(seq);
        }
        self.head = Some(seq);
        Ok(())
    }

    /// The Checkpoint of this state, a function of the log alone.
    pub fn to_checkpoint(&self) -> Result<Bytes, CheckpointError> {
        let json = serde_json::to_vec(&Checkpoint {
            format: ENTRY_FORMAT,
            seq: self.head,
            documents: &self.documents,
        })?;
        Ok(zstd::encode_all(json.as_slice(), zstd::DEFAULT_COMPRESSION_LEVEL)?.into())
    }

    pub fn from_checkpoint(bytes: &[u8]) -> Result<Self, CheckpointError> {
        let checkpoint: Checkpoint<BTreeMap<DocId, Document>> =
            serde_json::from_slice(&zstd::decode_all(bytes)?)?;
        if checkpoint.format != ENTRY_FORMAT {
            return Err(CheckpointError::Invalid(format!(
                "it has format {}",
                checkpoint.format
            )));
        }
        let mut slugs = BTreeMap::new();
        for document in checkpoint.documents.values() {
            if document.removed.is_some() {
                continue;
            }
            for slug in document.slugs() {
                if slugs
                    .insert((document.kind, slug.clone()), document.id)
                    .is_some()
                {
                    return Err(CheckpointError::Invalid(format!(
                        "two Documents hold the Slug {}/{slug}",
                        document.kind
                    )));
                }
            }
        }
        Ok(Self {
            head: checkpoint.seq,
            documents: checkpoint.documents,
            slugs,
        })
    }

    fn insert(&mut self, document: Document) {
        let id = document.id;
        for slug in document.slugs() {
            self.slugs.insert((document.kind, slug.clone()), id);
        }
        self.documents.insert(id, document);
    }

    /// Changes a Document and brings its Slugs in the index up to date.
    fn edit(&mut self, id: DocId, change: impl FnOnce(&mut Document)) {
        let Some(document) = self.documents.get_mut(&id) else {
            return;
        };
        for slug in document.slugs() {
            let key = (document.kind, slug.clone());
            if self.slugs.get(&key) == Some(&id) {
                self.slugs.remove(&key);
            }
        }
        change(document);
        if document.removed.is_none() {
            for slug in document.slugs() {
                self.slugs.insert((document.kind, slug.clone()), id);
            }
        }
    }

    fn existing(&self, id: DocId) -> Result<&Document, Rejection> {
        self.resolve(&DocRef::Id(id))
    }

    fn live(&self, id: DocId) -> Result<&Document, Rejection> {
        let document = self.existing(id)?;
        match document.removed {
            Some(_) => Err(Rejection::Removed { doc: id }),
            None => Ok(document),
        }
    }

    fn unused_id(&self, id: DocId) -> Result<(), Rejection> {
        match self.document(id) {
            Some(_) => Err(Rejection::AlreadyExists {
                what: format!("Document {id}"),
            }),
            None => Ok(()),
        }
    }

    fn free_slug(&self, kind: Kind, slug: &Slug, doc: DocId) -> Result<(), Rejection> {
        match self.slugs.get(&(kind, slug.clone())) {
            Some(&by) if by != doc => Err(Rejection::SlugTaken {
                kind,
                slug: slug.clone(),
                by,
            }),
            _ => Ok(()),
        }
    }
}

fn require_base(document: &Document, base: RevId) -> Result<(), Rejection> {
    if document.current == base {
        Ok(())
    } else {
        Err(Rejection::Conflict {
            doc: document.id,
            current: document.current,
        })
    }
}

/// Only a proposed ADR can still be rewritten or removed.
fn require_proposed(document: &Document) -> Result<(), Rejection> {
    match document.adr_status {
        Some(AdrStatus::Proposed) | None => Ok(()),
        Some(status) => Err(Rejection::Frozen {
            doc: document.id,
            status,
        }),
    }
}

fn require_content(document: &Document, rev: RevId) -> Result<(), Rejection> {
    match document.erased(rev) {
        Some(seq) => Err(Rejection::Erased {
            doc: document.id,
            rev,
            seq,
        }),
        None => Ok(()),
    }
}

fn unused_revision(document: &Document, rev: RevId) -> Result<(), Rejection> {
    match document.revision(rev) {
        Some(_) => Err(Rejection::AlreadyExists {
            what: format!("Revision {rev}"),
        }),
        None => Ok(()),
    }
}

fn no_such_entry(entry: RevId) -> Rejection {
    Rejection::NotFound {
        what: format!("Journal Entry {entry} in this Journal"),
    }
}

/// Titles, tags and reasons are shown on one line.
fn check_text(field: &str, text: &str) -> Result<(), Rejection> {
    if text.trim().is_empty() || text.contains(char::is_control) {
        Err(Rejection::Invalid(format!(
            "the {field} {text:?} is not usable. Give one line of text that is not blank"
        )))
    } else {
        Ok(())
    }
}

fn check_tags(tags: &[String]) -> Result<(), Rejection> {
    tags.iter().try_for_each(|tag| check_text("tag", tag))
}
