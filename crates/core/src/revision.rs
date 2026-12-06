//! The Revision file: Markdown with YAML frontmatter, holding only what the author controls
//! (spec §3). Everything recorded automatically is in the Revision Envelope instead.

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::document::{AdrStatus, Kind, Slug};
use crate::store::{DocId, RevId};

const FENCE: &str = "---\n";

#[derive(Debug, thiserror::Error)]
pub enum FrontmatterError {
    #[error("a Revision file starts and ends its frontmatter with a '---' line")]
    Missing,
    #[error("invalid frontmatter: {0}")]
    Yaml(#[from] yaml_serde::Error),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DocumentFrontmatter {
    pub id: DocId,
    pub kind: Kind,
    pub title: String,
    pub slug: Slug,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<AdrStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<DocId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EntryFrontmatter {
    pub journal: DocId,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corrects: Option<RevId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revision<F> {
    pub frontmatter: F,
    /// Everything after the closing fence, byte for byte.
    pub body: String,
}

impl<F: Serialize + DeserializeOwned> Revision<F> {
    pub fn to_markdown(&self) -> Result<String, FrontmatterError> {
        let yaml = yaml_serde::to_string(&self.frontmatter)?;
        Ok(format!("{FENCE}{yaml}{FENCE}{}", self.body))
    }

    pub fn parse(text: &str) -> Result<Self, FrontmatterError> {
        let rest = text.strip_prefix(FENCE).ok_or(FrontmatterError::Missing)?;
        // YAML indents the continuation lines of a value, so only the fence starts a line with it.
        let mut end = 0;
        for line in rest.split_inclusive('\n') {
            if line == FENCE {
                return Ok(Self {
                    frontmatter: yaml_serde::from_str(&rest[..end])?,
                    body: rest[end + FENCE.len()..].to_owned(),
                });
            }
            end += line.len();
        }
        Err(FrontmatterError::Missing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AWKWARD: [&str; 22] = [
        "plain",
        "",
        " padded ",
        "null",
        "~",
        "true",
        "yes",
        "123",
        "1e5",
        "0x1F",
        "2026-12-05",
        "key: value # not a comment",
        "- item",
        "[not, a, list]",
        "{not: a map}",
        "quote \" and ' and \\",
        "---",
        "first\n---\nlast",
        "trailing newline\n",
        "tab\tand\r\ncarriage return",
        "unicode: café 日本 🎉 \u{85}\u{2028}\u{7f}\u{feff}",
        "&anchor *alias !tag |block >folded %directive @at `tick",
    ];

    const BODIES: [&str; 6] = [
        "",
        "# Title\n",
        "no trailing newline",
        "\n\nleading blank lines\n\n\n",
        "---\nlooks: like frontmatter\n---\n",
        "windows\r\nline endings\r\n",
    ];

    fn round_trips<F>(revision: Revision<F>)
    where
        F: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
    {
        let text = revision.to_markdown().unwrap();
        let parsed = Revision::<F>::parse(&text).unwrap();
        assert_eq!(parsed, revision, "{text:?}");
        assert_eq!(parsed.to_markdown().unwrap(), text);
    }

    #[test]
    fn document_files_round_trip_exactly() {
        for (index, text) in AWKWARD.iter().enumerate() {
            round_trips(Revision {
                frontmatter: DocumentFrontmatter {
                    id: DocId::generate(),
                    kind: Kind::Adr,
                    title: (*text).to_owned(),
                    slug: Slug::new("use-postgres").unwrap(),
                    tags: vec![(*text).to_owned(), "plain".to_owned()],
                    status: Some(AdrStatus::Proposed),
                    supersedes: Some(DocId::generate()),
                },
                body: BODIES[index % BODIES.len()].to_owned(),
            });
        }
        for slug in ["null", "true", "123", "1e5", "0x1f"] {
            round_trips(Revision {
                frontmatter: DocumentFrontmatter {
                    id: DocId::generate(),
                    kind: Kind::Doc,
                    title: "t".to_owned(),
                    slug: Slug::new(slug).unwrap(),
                    tags: Vec::new(),
                    status: None,
                    supersedes: None,
                },
                body: String::new(),
            });
        }
    }

    #[test]
    fn journal_entry_files_round_trip_exactly() {
        for body in BODIES {
            for corrects in [None, Some(RevId::generate())] {
                round_trips(Revision {
                    frontmatter: EntryFrontmatter {
                        journal: DocId::generate(),
                        tags: Vec::new(),
                        corrects,
                    },
                    body: body.to_owned(),
                });
            }
        }
    }

    #[test]
    fn the_layout_is_readable_markdown() {
        let id = DocId::generate();
        let text = Revision {
            frontmatter: DocumentFrontmatter {
                id,
                kind: Kind::Doc,
                title: "Auth flow".to_owned(),
                slug: Slug::new("auth-flow").unwrap(),
                tags: vec!["auth".to_owned()],
                status: None,
                supersedes: None,
            },
            body: "Body.\n".to_owned(),
        }
        .to_markdown()
        .unwrap();
        assert_eq!(
            text,
            format!(
                "---\nid: {id}\nkind: doc\ntitle: Auth flow\nslug: auth-flow\ntags:\n- auth\n---\nBody.\n"
            )
        );
    }

    #[test]
    fn files_without_frontmatter_or_with_unknown_fields_are_rejected() {
        for text in ["", "# no frontmatter\n", "---\njournal: x\n"] {
            assert!(matches!(
                Revision::<EntryFrontmatter>::parse(text),
                Err(FrontmatterError::Missing)
            ));
        }
        let text = format!("---\njournal: {}\nsurprise: 1\n---\n", DocId::generate());
        assert!(matches!(
            Revision::<EntryFrontmatter>::parse(&text),
            Err(FrontmatterError::Yaml(_))
        ));
    }
}
