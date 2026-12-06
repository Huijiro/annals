//! What a Change Log entry records: the operation and its Revision Envelope (spec §5).

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::document::{AdrStatus, Kind, Slug};
use crate::reference::Pin;
use crate::store::{DocId, RevId, StoreId};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Author {
    pub name: String,
    pub email: String,
}

/// The facts recorded automatically with each change. None of them are typed by hand.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevisionEnvelope {
    pub author: Author,
    #[schemars(with = "String")]
    pub at: Timestamp,
    /// The normalised git remote.
    pub repo: Option<String>,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub base_revision: Option<RevId>,
    pub pins: Vec<Pin>,
    /// Whether the working tree differed from HEAD.
    pub dirty: bool,
    /// Set on what `import` wrote. An older binary stops at such an entry, as at any field
    /// it does not know (ADR 0009), so it is left out everywhere else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported: Option<ImportSource>,
}

/// The file a Revision was imported from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportSource {
    /// Relative to the repository root.
    pub path: String,
    /// The last commit that touched the file; `None` for one git has never committed.
    pub commit: Option<String>,
    /// The git blob hash of the file as it was imported.
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewJournal {
    pub slug: Slug,
    pub title: String,
}

/// One committed operation. An older binary must stop at anything it does not know here
/// (ADR 0009), which is why unknown fields are refused too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Create {
        doc: DocId,
        rev: RevId,
        kind: Kind,
        slug: Slug,
        title: String,
        tags: Vec<String>,
        /// An ADR without one is proposed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        adr_status: Option<AdrStatus>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        supersedes: Option<DocId>,
        /// Former names the Document arrives with, such as an imported ADR's numbered one.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        aliases: Vec<Slug>,
    },
    /// The new body is the `rev` object; the other fields are only present when they change.
    Revise {
        doc: DocId,
        rev: RevId,
        base: RevId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slug: Option<Slug>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tags: Option<Vec<String>>,
    },
    AppendJournal {
        journal: DocId,
        entry: RevId,
        /// Present on the first append, which creates the Journal.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        create_journal: Option<NewJournal>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        corrects: Option<RevId>,
    },
    SetAdrStatus {
        doc: DocId,
        base: RevId,
        status: AdrStatus,
    },
    /// A Revision with an unchanged body and new Pins.
    Repin { doc: DocId, rev: RevId, base: RevId },
    Remove {
        doc: DocId,
        base: RevId,
        reason: String,
    },
    Restore {
        doc: DocId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slug: Option<Slug>,
    },
    /// The content of one Revision or Journal Entry is destroyed (ADR 0008). The entry names
    /// it and nothing of what it said. An older binary stops here, as at any unknown operation.
    Erased {
        doc: DocId,
        rev: RevId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The Project now lives in another Store. It is the last entry of this log: replay stops
    /// at it, so nothing can be written after it. An older binary stops here too.
    Moved { to: StoreId },
}

impl Change {
    /// The Document the change is about; `moved` is about the whole Project.
    pub fn doc(&self) -> Option<DocId> {
        Some(match self {
            Self::Create { doc, .. }
            | Self::Revise { doc, .. }
            | Self::SetAdrStatus { doc, .. }
            | Self::Repin { doc, .. }
            | Self::Remove { doc, .. }
            | Self::Restore { doc, .. }
            | Self::Erased { doc, .. } => *doc,
            Self::AppendJournal { journal, .. } => *journal,
            Self::Moved { .. } => return None,
        })
    }

    /// The Revision the change commits, if it commits one.
    pub fn revision(&self) -> Option<RevId> {
        match self {
            Self::Create { rev, .. } | Self::Revise { rev, .. } | Self::Repin { rev, .. } => {
                Some(*rev)
            }
            Self::AppendJournal { entry, .. } => Some(*entry),
            Self::SetAdrStatus { .. }
            | Self::Remove { .. }
            | Self::Restore { .. }
            | Self::Erased { .. }
            | Self::Moved { .. } => None,
        }
    }
}
