//! What a Document is: its Kind, Slug and ADR status (spec §3).

use std::fmt;
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ulid::Ulid;

use crate::store::DocId;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
    #[error("{0:?} is not a Kind. Use doc, adr or journal")]
    Kind(String),
    #[error("{0:?} is not an ADR status. Use proposed, accepted, rejected or deprecated")]
    AdrStatus(String),
    #[error(
        "{0:?} is not a Slug. Use at most {max} characters: lowercase letters and digits, joined \
         by single '-'",
        max = Slug::MAX_LEN
    )]
    Slug(String),
    #[error("{0:?} does not name a Document. Use its id, or kind/slug such as adr/use-postgres")]
    DocRef(String),
}

/// The category of a Document, which determines its lifecycle rules.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Kind {
    Doc,
    Adr,
    Journal,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Doc => "doc",
            Self::Adr => "adr",
            Self::Journal => "journal",
        }
    }
}

impl FromStr for Kind {
    type Err = NameError;

    fn from_str(text: &str) -> Result<Self, NameError> {
        match text {
            "doc" => Ok(Self::Doc),
            "adr" => Ok(Self::Adr),
            "journal" => Ok(Self::Journal),
            _ => Err(NameError::Kind(text.to_owned())),
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AdrStatus {
    Proposed,
    Accepted,
    Rejected,
    Deprecated,
}

impl AdrStatus {
    pub fn can_become(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Proposed, Self::Accepted | Self::Rejected) | (Self::Accepted, Self::Deprecated)
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
            Self::Deprecated => "deprecated",
        }
    }
}

impl FromStr for AdrStatus {
    type Err = NameError;

    fn from_str(text: &str) -> Result<Self, NameError> {
        match text {
            "proposed" => Ok(Self::Proposed),
            "accepted" => Ok(Self::Accepted),
            "rejected" => Ok(Self::Rejected),
            "deprecated" => Ok(Self::Deprecated),
            _ => Err(NameError::AdrStatus(text.to_owned())),
        }
    }
}

impl fmt::Display for AdrStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A Document's human-readable handle: `[a-z0-9]+(-[a-z0-9]+)*`, at most [`Slug::MAX_LEN`] long.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(try_from = "String", into = "String")]
pub struct Slug(String);

impl Slug {
    pub const MAX_LEN: usize = 80;

    pub fn new(text: impl Into<String>) -> Result<Self, NameError> {
        let text = text.into();
        let valid = text.len() <= Self::MAX_LEN
            && text.split('-').all(|word| {
                !word.is_empty()
                    && word
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            });
        if valid {
            Ok(Self(text))
        } else {
            Err(NameError::Slug(text))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The closest Slug to `text`, such as `feat-auth-v2` for the branch `feat/Auth_v2`. `None` when
/// `text` has no ASCII letter or digit.
pub fn slugify(text: &str) -> Option<Slug> {
    let words: Vec<String> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let mut joined = words.join("-");
    joined.truncate(Slug::MAX_LEN);
    Slug::new(joined.trim_end_matches('-')).ok()
}

impl TryFrom<String> for Slug {
    type Error = NameError;

    fn try_from(text: String) -> Result<Self, NameError> {
        Self::new(text)
    }
}

impl From<Slug> for String {
    fn from(slug: Slug) -> Self {
        slug.0
    }
}

impl FromStr for Slug {
    type Err = NameError;

    fn from_str(text: &str) -> Result<Self, NameError> {
        Self::new(text)
    }
}

impl fmt::Display for Slug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// How a caller names a Document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocRef {
    Id(DocId),
    /// A current Slug or an alias. Removed Documents are only reachable by id.
    Slug(Kind, Slug),
}

impl From<DocId> for DocRef {
    fn from(id: DocId) -> Self {
        Self::Id(id)
    }
}

impl FromStr for DocRef {
    type Err = NameError;

    fn from_str(text: &str) -> Result<Self, NameError> {
        match text.split_once('/') {
            Some((kind, slug)) => Ok(Self::Slug(kind.parse()?, slug.parse()?)),
            None => Ulid::from_string(text)
                .map(|id| Self::Id(DocId(id)))
                .map_err(|_| NameError::DocRef(text.to_owned())),
        }
    }
}

impl fmt::Display for DocRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Id(id) => id.fmt(f),
            Self::Slug(kind, slug) => write!(f, "{kind}/{slug}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_are_lowercase_words_joined_by_single_dashes() {
        let longest = "a".repeat(Slug::MAX_LEN);
        for good in ["a", "use-postgres", "v1-m2", "0", longest.as_str()] {
            assert!(Slug::new(good).is_ok(), "{good:?}");
        }
        let too_long = "a".repeat(Slug::MAX_LEN + 1);
        for bad in [
            "",
            "-a",
            "a-",
            "a--b",
            "A",
            "a_b",
            "a/b",
            "é",
            "a b",
            too_long.as_str(),
        ] {
            assert!(Slug::new(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn slugify_turns_branch_names_into_slugs() {
        let slug = |text| slugify(text).map(String::from);
        assert_eq!(slug("feat/Auth_v2").as_deref(), Some("feat-auth-v2"));
        assert_eq!(slug("--v1//m2-git.").as_deref(), Some("v1-m2-git"));
        assert_eq!(slug("café").as_deref(), Some("caf"));
        assert_eq!(slug("//"), None);
        assert_eq!(slug("日本"), None);
        // Truncation never leaves a trailing dash.
        let long = format!("{}/tail", "a".repeat(Slug::MAX_LEN - 1));
        assert_eq!(slug(&long), Some("a".repeat(Slug::MAX_LEN - 1)));
    }

    #[test]
    fn closed_sets_reject_unknown_values() {
        assert!("plan".parse::<Kind>().is_err());
        assert!("superseded".parse::<AdrStatus>().is_err());
        assert!(serde_json::from_str::<AdrStatus>("\"superseded\"").is_err());
        assert!("use-postgres".parse::<DocRef>().is_err());
        assert_eq!(
            "adr/use-postgres".parse::<DocRef>().unwrap().to_string(),
            "adr/use-postgres"
        );
    }
}
