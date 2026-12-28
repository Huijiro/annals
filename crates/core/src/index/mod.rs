//! The local, rebuildable search Index (spec §7). This module fixes the seam between the
//! Index implementation and the operations layer so both can be built independently;
//! outside Index adapters later implement the same trait.

mod scan;
pub mod sqlite;

use async_trait::async_trait;
use jiff::Timestamp;

use crate::document::{AdrStatus, Kind, Slug};
use crate::reference::Pin;
use crate::state::ProjectState;
use crate::store::{DocId, RevId, Seq, Store, StoreError};

pub use scan::ScanIndex;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchQuery {
    /// Full-text terms, all of which a hit has to hold. When nothing does, those holding some
    /// are given instead, with `SearchPage::partial` set. `None` lists by recency instead of
    /// ranking.
    pub text: Option<String>,
    /// Empty means every Kind.
    pub kinds: Vec<Kind>,
    /// Empty means every status. Only meaningful for ADRs.
    pub adr_statuses: Vec<AdrStatus>,
    /// A hit must carry all of these tags.
    pub tags: Vec<String>,
    /// Matches Journal Entries written on this branch.
    pub branch: Option<String>,
    pub since: Option<Timestamp>,
    pub until: Option<Timestamp>,
    /// Exact repo-relative path; matches Documents with a Repo Reference to it.
    pub references_path: Option<String>,
    /// Restricts hits to these Documents. The operations layer uses it for filters the
    /// Index cannot answer itself, such as staleness, which is computed at query time.
    pub only_docs: Option<Vec<DocId>>,
    pub include_superseded: bool,
    pub include_removed: bool,
    pub limit: usize,
    /// Opaque cursor from a previous `SearchPage::next_cursor`.
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub doc: DocId,
    pub kind: Kind,
    pub slug: Slug,
    pub title: String,
    pub adr_status: Option<AdrStatus>,
    pub superseded: bool,
    pub removed: bool,
    /// Set when the hit is a single Journal Entry rather than a whole Document.
    pub journal_entry: Option<RevId>,
    pub branch: Option<String>,
    /// When the hit's Revision or Journal Entry was written.
    pub at: Timestamp,
    pub tags: Vec<String>,
    pub snippet: String,
    /// The Pins of the hit's Revision, so the caller can compute staleness.
    pub pins: Vec<Pin>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPage {
    pub hits: Vec<SearchHit>,
    pub next_cursor: Option<String>,
    /// The last Change Log entry the Index had applied when it answered.
    pub as_of: Option<Seq>,
    /// True when a catch-up could not run, for example because another process held the
    /// Index's write lock, so results may lag the Change Log.
    pub may_be_behind: bool,
    /// True when no hit holds every word looked for, so that these hold only some.
    pub partial: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatchUp {
    pub as_of: Option<Seq>,
    pub applied: u64,
    pub may_be_behind: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    #[error("the Index could not be opened at {path}: {reason}")]
    Open { path: String, reason: String },
    #[error("the Index is corrupt ({0}); run `annals index rebuild`")]
    Corrupt(String),
    #[error("Index database error: {0}")]
    Database(String),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("invalid search query: {0}")]
    InvalidQuery(String),
}

#[async_trait]
pub trait Index: Send + Sync {
    /// Brings the Index up to `state`, the Project's state after its own sync. Bodies are
    /// read from `store`. Never blocks for long: if another process is writing, it returns
    /// with `may_be_behind` set instead of waiting.
    async fn catch_up(
        &self,
        store: &dyn Store,
        state: &ProjectState,
    ) -> Result<CatchUp, IndexError>;

    async fn search(&self, query: &SearchQuery) -> Result<SearchPage, IndexError>;

    /// Documents (not removed) whose current Revision has a Repo Reference to `path`.
    async fn referencing(&self, path: &str) -> Result<Vec<DocId>, IndexError>;
}

/// The words of an identifier written as one: `customer` and `Id` for `customerId`, `verify`
/// and `token` for `verify_token`. Empty when it is a single word.
fn identifier_words(identifier: &str) -> Vec<&str> {
    let mut words = Vec::new();
    for piece in identifier.split(|c: char| !c.is_alphanumeric()) {
        let chars: Vec<(usize, char)> = piece.char_indices().collect();
        let mut start = 0;
        for (index, &(at, c)) in chars.iter().enumerate().skip(1) {
            let after_lower = !chars[index - 1].1.is_uppercase();
            let before_lower = chars.get(index + 1).is_some_and(|(_, c)| c.is_lowercase());
            // `userId` splits before the I, and `HTTPServer` before the S.
            if c.is_uppercase() && (after_lower || before_lower) {
                words.push(&piece[start..at]);
                start = at;
            }
        }
        if start < piece.len() {
            words.push(&piece[start..]);
        }
    }
    if words.len() < 2 {
        words.clear();
    }
    words
}

/// The words of every identifier in a text, each identifier counted once.
fn words_of_identifiers(text: &str) -> String {
    let mut seen = std::collections::HashSet::new();
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|identifier| seen.insert(*identifier))
        .flat_map(identifier_words)
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_come_apart_into_words() {
        for (identifier, words) in [
            ("customerId", &["customer", "Id"][..]),
            ("HTTPServer", &["HTTP", "Server"]),
            ("verify_token", &["verify", "token"]),
            ("SCHEMA_VERSION", &["SCHEMA", "VERSION"]),
            ("éclairÀLaCrème", &["éclair", "À", "La", "Crème"]),
            ("word", &[]),
            ("Word", &[]),
            ("HTTP", &[]),
            ("__", &[]),
        ] {
            assert_eq!(identifier_words(identifier), words, "{identifier}");
        }
        assert_eq!(
            words_of_identifiers("Set userId, then `userId` or max_age."),
            "user Id max age"
        );
    }
}
