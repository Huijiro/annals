//! An Index that keeps every latest body in memory and scans it for each query. It has no
//! ranking worth the name and starts from nothing in every process, so it only suits tests and
//! small Projects.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::collections::hash_map::Entry;

use async_trait::async_trait;
use tokio::sync::RwLock;

use super::{CatchUp, Index, IndexError, SearchHit, SearchPage, SearchQuery, identifier_words};
use crate::change::RevisionEnvelope;
use crate::document::Kind;
use crate::reference::repo_references;
use crate::revision::{DocumentFrontmatter, EntryFrontmatter, Revision};
use crate::state::{Document, ProjectState, RevisionRecord};
use crate::store::{DocId, ProjectId, RevId, Store};

const SNIPPET_CHARS: usize = 160;
const SNIPPET_LEAD: usize = 40;

/// A Revision's content, which never changes once read.
#[derive(Debug)]
struct Content {
    body: String,
    /// Journal Entries only.
    tags: Vec<String>,
    paths: Vec<String>,
    envelope: RevisionEnvelope,
}

#[derive(Debug, Default)]
struct Snapshot {
    state: ProjectState,
    contents: HashMap<(DocId, RevId), Content>,
}

#[derive(Debug)]
pub struct ScanIndex {
    project: ProjectId,
    snapshot: RwLock<Snapshot>,
}

impl ScanIndex {
    pub fn new(project: ProjectId) -> Self {
        Self {
            project,
            snapshot: RwLock::default(),
        }
    }

    /// The content of an erased Revision: only when and where it was written.
    async fn nothing(
        &self,
        store: &dyn Store,
        document: &Document,
        record: RevisionRecord,
    ) -> Result<Content, IndexError> {
        Ok(Content {
            body: String::new(),
            tags: Vec::new(),
            paths: Vec::new(),
            envelope: self.envelope(store, document, record).await?,
        })
    }

    async fn envelope(
        &self,
        store: &dyn Store,
        document: &Document,
        record: RevisionRecord,
    ) -> Result<RevisionEnvelope, IndexError> {
        let found = store.entry(&self.project, record.seq).await?;
        found.map(|entry| entry.envelope).ok_or_else(|| {
            IndexError::Corrupt(format!(
                "Revision {} of {} names Change Log entry {}, now gone",
                record.rev, document.id, record.seq
            ))
        })
    }

    async fn content(
        &self,
        store: &dyn Store,
        document: &Document,
        record: RevisionRecord,
    ) -> Result<Content, IndexError> {
        let (doc, rev) = (document.id, record.rev);
        let damaged = |what: String| IndexError::Corrupt(format!("Revision {rev} of {doc} {what}"));
        let bytes = store
            .revision(&self.project, doc, rev)
            .await?
            .ok_or_else(|| damaged("is missing from the Store".to_owned()))?;
        let text = std::str::from_utf8(&bytes).map_err(|error| damaged(error.to_string()))?;
        let (body, tags) = if document.kind == Kind::Journal {
            let file = Revision::<EntryFrontmatter>::parse(text)
                .map_err(|error| damaged(error.to_string()))?;
            (file.body, file.frontmatter.tags)
        } else {
            let file = Revision::<DocumentFrontmatter>::parse(text)
                .map_err(|error| damaged(error.to_string()))?;
            (file.body, Vec::new())
        };
        let envelope = self.envelope(store, document, record).await?;
        let paths = repo_references(&body)
            .map_err(|error| damaged(error.to_string()))?
            .into_iter()
            .map(|reference| reference.path)
            .collect();
        Ok(Content {
            body,
            tags,
            paths,
            envelope,
        })
    }
}

/// The Revisions that are searchable: every Entry of a Journal, otherwise the latest.
fn indexed(document: &Document) -> &[RevisionRecord] {
    if document.kind == Kind::Journal {
        &document.revisions
    } else {
        let latest = document.revisions.len().saturating_sub(1);
        &document.revisions[latest..]
    }
}

#[async_trait]
impl Index for ScanIndex {
    async fn catch_up(
        &self,
        store: &dyn Store,
        state: &ProjectState,
    ) -> Result<CatchUp, IndexError> {
        let mut snapshot = self.snapshot.write().await;
        let before = snapshot.state.head().map_or(0, |head| head.0);
        let after = state.head().map_or(0, |head| head.0);
        // A caller holding an older state must not take the Index back.
        if after >= before {
            for document in state.documents() {
                for record in &document.revisions {
                    if record.erased.is_some() {
                        snapshot.contents.remove(&(document.id, record.rev));
                    }
                }
                for &record in indexed(document) {
                    let key = (document.id, record.rev);
                    if let Entry::Vacant(missing) = snapshot.contents.entry(key) {
                        // An erased Journal Entry is no hit; an erased current Revision is one
                        // without a body, so that the Document is still found by name.
                        let content = match record.erased {
                            None => self.content(store, document, record).await?,
                            Some(_) if document.kind == Kind::Journal => continue,
                            Some(_) => self.nothing(store, document, record).await?,
                        };
                        missing.insert(content);
                    }
                }
            }
            snapshot.state = state.clone();
        }
        Ok(CatchUp {
            as_of: snapshot.state.head(),
            applied: after.saturating_sub(before),
            may_be_behind: false,
        })
    }

    async fn search(&self, query: &SearchQuery) -> Result<SearchPage, IndexError> {
        let offset = match &query.cursor {
            Some(cursor) => cursor.parse::<usize>().map_err(|_| {
                IndexError::InvalidQuery(format!("{cursor:?} is not a cursor of this search"))
            })?,
            None => 0,
        };
        if query.limit == 0 {
            return Err(IndexError::InvalidQuery(
                "the limit must be at least 1".to_owned(),
            ));
        }
        let terms: Vec<Term> = query
            .text
            .iter()
            .flat_map(|text| text.split_whitespace())
            .map(Term::new)
            .collect();
        let snapshot = self.snapshot.read().await;
        let mut found = find(&snapshot, query, &terms, true);
        let partial = found.is_empty() && terms.len() > 1;
        if partial {
            found = find(&snapshot, query, &terms, false);
        }
        // Ties, and searches without terms, list the newest first.
        found.sort_by_key(|(score, hit)| {
            Reverse((*score, hit.at, hit.journal_entry, Reverse(hit.doc)))
        });
        let end = offset.saturating_add(query.limit);
        let next_cursor = (end < found.len()).then(|| end.to_string());
        Ok(SearchPage {
            partial: partial && !found.is_empty(),
            hits: found
                .into_iter()
                .skip(offset)
                .take(query.limit)
                .map(|(_, hit)| hit)
                .collect(),
            next_cursor,
            as_of: snapshot.state.head(),
            may_be_behind: false,
        })
    }

    async fn referencing(&self, path: &str) -> Result<Vec<DocId>, IndexError> {
        let snapshot = self.snapshot.read().await;
        Ok(snapshot
            .state
            .documents()
            .filter(|document| document.removed.is_none())
            .filter(|document| {
                snapshot
                    .contents
                    .get(&(document.id, document.current))
                    .is_some_and(|content| content.paths.iter().any(|found| found == path))
            })
            .map(|document| document.id)
            .collect())
    }
}

/// A word looked for, and the words it is made of if it is an identifier.
struct Term {
    whole: String,
    words: Vec<String>,
}

impl Term {
    fn new(text: &str) -> Self {
        Self {
            whole: text.to_lowercase(),
            words: identifier_words(text)
                .into_iter()
                .map(str::to_lowercase)
                .collect(),
        }
    }

    fn is_in(&self, text: &str) -> bool {
        text.contains(&self.whole)
            || !self.words.is_empty() && self.words.iter().all(|word| text.contains(word))
    }
}

/// The hits that hold all of the terms, or any of them, with their scores.
fn find(
    snapshot: &Snapshot,
    query: &SearchQuery,
    terms: &[Term],
    all: bool,
) -> Vec<(u32, SearchHit)> {
    let mut found = Vec::new();
    for document in snapshot.state.documents() {
        let superseded = !snapshot.state.superseded_by(document.id).is_empty();
        if !matches_document(query, document, superseded) {
            continue;
        }
        for record in indexed(document) {
            let Some(content) = snapshot.contents.get(&(document.id, record.rev)) else {
                continue;
            };
            if !matches_content(query, document, content) {
                continue;
            }
            let Some(score) = score(terms, all, document, content) else {
                continue;
            };
            let journal = document.kind == Kind::Journal;
            found.push((
                score,
                SearchHit {
                    doc: document.id,
                    kind: document.kind,
                    slug: document.slug.clone(),
                    title: document.title.clone(),
                    adr_status: document.adr_status,
                    superseded,
                    removed: document.removed.is_some(),
                    journal_entry: journal.then_some(record.rev),
                    branch: content.envelope.branch.clone(),
                    at: content.envelope.at,
                    tags: if journal {
                        content.tags.clone()
                    } else {
                        document.tags.clone()
                    },
                    snippet: snippet(&content.body, terms),
                    pins: content.envelope.pins.clone(),
                },
            ));
        }
    }
    found
}

/// The filters that hold for a whole Document.
fn matches_document(query: &SearchQuery, document: &Document, superseded: bool) -> bool {
    (query.kinds.is_empty() || query.kinds.contains(&document.kind))
        && (query.adr_statuses.is_empty()
            || document
                .adr_status
                .is_some_and(|status| query.adr_statuses.contains(&status)))
        && query
            .only_docs
            .as_ref()
            .is_none_or(|only| only.contains(&document.id))
        && (query.include_superseded || !superseded)
        && (query.include_removed || document.removed.is_none())
}

/// The filters that depend on the Revision or Journal Entry.
fn matches_content(query: &SearchQuery, document: &Document, content: &Content) -> bool {
    query
        .tags
        .iter()
        .all(|tag| document.tags.contains(tag) || content.tags.contains(tag))
        && query.branch.as_ref().is_none_or(|branch| {
            document.kind == Kind::Journal && content.envelope.branch.as_ref() == Some(branch)
        })
        && query.since.is_none_or(|since| content.envelope.at >= since)
        && query.until.is_none_or(|until| content.envelope.at <= until)
        && query
            .references_path
            .as_ref()
            .is_none_or(|path| content.paths.contains(path))
}

/// `None` unless every term appears somewhere, or any of them does if that will do.
fn score(terms: &[Term], all: bool, document: &Document, content: &Content) -> Option<u32> {
    if terms.is_empty() {
        return Some(0);
    }
    let title = document.title.to_lowercase();
    let labels = std::iter::once(&document.slug)
        .chain(&document.aliases)
        .map(|slug| slug.as_str())
        .chain(document.tags.iter().map(String::as_str))
        .chain(content.tags.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let body = content.body.to_lowercase();
    let weights = terms.iter().map(|term| {
        [(&title, 5), (&labels, 3), (&body, 1)]
            .into_iter()
            .filter(|(text, _)| term.is_in(text))
            .map(|(_, weight)| weight)
            .sum::<u32>()
    });
    let total = weights.clone().sum();
    let enough = if all {
        weights.into_iter().all(|weight| weight > 0)
    } else {
        total > 0
    };
    enough.then_some(total)
}

/// A line of the body around the first term found in it, or its first line.
fn snippet(body: &str, terms: &[Term]) -> String {
    let lines = || body.lines().map(str::trim).filter(|line| !line.is_empty());
    let hit = lines().find_map(|line| {
        let lower = line.to_lowercase();
        let at = terms.iter().find_map(|term| lower.find(&term.whole))?;
        // Counted in characters, since lowercasing can change byte offsets.
        Some((line, lower[..at].chars().count()))
    });
    let Some((line, at)) = hit.or_else(|| lines().next().map(|line| (line, 0))) else {
        return String::new();
    };
    let start = at.saturating_sub(SNIPPET_LEAD);
    let mut text: String = line.chars().skip(start).take(SNIPPET_CHARS).collect();
    if start > 0 {
        text.insert(0, '…');
    }
    if line.chars().count() > start + SNIPPET_CHARS {
        text.push('…');
    }
    text
}
