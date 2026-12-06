//! Repo References, their Pins and Staleness (spec §4, ADR 0005).

use std::path::PathBuf;

use mcp_docs_git::{GitError, Repo};
use pulldown_cmark::{Event, Options, Parser, Tag};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

const SCHEME: &str = "repo:";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "the Repo Reference {link:?} {reason}. Use a path relative to the repository root, such as \
     repo:src/lib.rs"
)]
pub struct InvalidReference {
    pub link: String,
    pub reason: &'static str,
}

/// One `repo:` link in a body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRef {
    /// Relative to the repository root, with `/` separators; `.` is the root itself.
    pub path: String,
    /// `L10-40` or a symbol name, used only for display and navigation.
    pub fragment: Option<String>,
    /// Written with a trailing `/`.
    pub directory: bool,
}

impl RepoRef {
    pub(crate) fn parse(link: &str) -> Option<Result<Self, InvalidReference>> {
        let target = link.strip_prefix(SCHEME)?;
        let invalid = |reason| InvalidReference {
            link: link.to_owned(),
            reason,
        };
        let (written, fragment) = match target.split_once('#') {
            Some((path, fragment)) => (path, Some(fragment.to_owned())),
            None => (target, None),
        };
        Some(if written.is_empty() {
            Err(invalid("names no path"))
        } else if written.starts_with('/') {
            Err(invalid("is an absolute path"))
        } else if written.split('/').any(|segment| segment == "..") {
            Err(invalid("leaves the repository"))
        } else {
            let segments: Vec<&str> = written
                .split('/')
                .filter(|segment| !matches!(*segment, "" | "."))
                .collect();
            Ok(Self {
                path: if segments.is_empty() {
                    ".".to_owned()
                } else {
                    segments.join("/")
                },
                fragment,
                directory: written.ends_with('/') || segments.is_empty(),
            })
        })
    }
}

/// The Repo References in a Markdown body, in order of appearance. A real CommonMark parser
/// decides what is a link, so code spans, code blocks and escapes need no rules of our own.
pub fn repo_references(body: &str) -> Result<Vec<RepoRef>, InvalidReference> {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS;
    Parser::new_ext(body, options)
        .filter_map(|event| match event {
            Event::Start(Tag::Link { dest_url, .. }) => RepoRef::parse(&dest_url),
            _ => None,
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PinTarget {
    File,
    Dir,
}

/// What a Repo Reference was checked against when its Revision was written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Pin {
    pub path: String,
    pub target: PinTarget,
    /// The git blob or tree hash of what was on disk; `None` if nothing was.
    pub hash: Option<String>,
    /// HEAD at the time, as context for finding renames.
    pub head: Option<String>,
    pub dirty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Staleness {
    Fresh,
    Changed,
    Moved {
        to: PathBuf,
    },
    Missing,
    /// There is nothing to compare with, so the reference is not reported as stale.
    Unverifiable,
}

fn on_disk(repo: &Repo, path: &str) -> Result<Option<(PinTarget, String)>, GitError> {
    if let Some(hash) = repo.hash_object(path)? {
        return Ok(Some((PinTarget::File, hash)));
    }
    Ok(repo.hash_tree(path)?.map(|hash| (PinTarget::Dir, hash)))
}

/// One Pin per distinct path.
pub fn pin(repo: &Repo, references: &[RepoRef]) -> Result<Vec<Pin>, GitError> {
    let head = repo.head()?;
    let mut pins: Vec<Pin> = Vec::new();
    for reference in references {
        if pins.iter().any(|pin| pin.path == reference.path) {
            continue;
        }
        let (target, hash) = match on_disk(repo, &reference.path)? {
            Some((target, hash)) => (target, Some(hash)),
            None if reference.directory => (PinTarget::Dir, None),
            None => (PinTarget::File, None),
        };
        pins.push(Pin {
            path: reference.path.clone(),
            target,
            hash,
            head: head.clone(),
            dirty: repo.is_dirty(&reference.path)?,
        });
    }
    Ok(pins)
}

/// Compares a Pin with the working tree as it is now. Never changes the Pin.
pub fn staleness(repo: Option<&Repo>, pin: &Pin) -> Result<Staleness, GitError> {
    let Some(repo) = repo else {
        return Ok(Staleness::Unverifiable);
    };
    if let Some((target, hash)) = on_disk(repo, &pin.path)? {
        return Ok(
            if target == pin.target && pin.hash.as_ref() == Some(&hash) {
                Staleness::Fresh
            } else {
                Staleness::Changed
            },
        );
    }
    // git only detects renames of files that existed, since a commit that existed.
    let (PinTarget::File, Some(_), Some(head)) = (pin.target, &pin.hash, &pin.head) else {
        return Ok(Staleness::Missing);
    };
    if !repo.commit_exists(head)? {
        return Ok(Staleness::Unverifiable);
    }
    Ok(match repo.renamed_since(head, &pin.path)? {
        Some(to) => Staleness::Moved { to },
        None => Staleness::Missing,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(body: &str) -> Vec<String> {
        repo_references(body)
            .unwrap()
            .into_iter()
            .map(|reference| reference.path)
            .collect()
    }

    #[test]
    fn links_and_autolinks_are_references() {
        let body = "See [auth](repo:src/auth.ts#L10-40), <repo:src/lib.rs#answer> and \
                    [spaced](<repo:docs/my file.md>).\n\n\
                    | table |\n|---|\n| [cell](repo:app/[id].tsx) |\n\n\
                    [by label][ref]\n\n[ref]: repo:./src/nested/ \"title\"\n";
        let found = repo_references(body).unwrap();
        let summary: Vec<_> = found
            .iter()
            .map(|r| (r.path.as_str(), r.fragment.as_deref(), r.directory))
            .collect();
        assert_eq!(
            summary,
            [
                ("src/auth.ts", Some("L10-40"), false),
                ("src/lib.rs", Some("answer"), false),
                ("docs/my file.md", None, false),
                ("app/[id].tsx", None, false),
                ("src/nested", None, true),
            ]
        );
    }

    #[test]
    fn code_escapes_images_and_other_schemes_are_not_references() {
        let body = "`[a](repo:in-span)` and `<repo:also-span>`\n\n\
                    ```md\n[b](repo:fenced)\n```\n\n\
                    ~~~\n<repo:tilde>\n~~~\n\n    [c](repo:indented)\n\n\
                    \\[d](repo:escaped) repo:bare <!-- [e](repo:comment) -->\n\n\
                    ![image](repo:logo.png) [web](https://example.invalid/repo:x)\n";
        assert_eq!(paths(body), [""; 0]);
        assert_eq!(paths("[root](repo:.)"), ["."]);
    }

    #[test]
    fn references_cannot_leave_the_repository() {
        for link in ["repo:", "repo:#L1", "repo:/etc/hostname", "repo:a/../../b"] {
            let error = repo_references(&format!("[x]({link})")).unwrap_err();
            assert_eq!(error.link, link);
        }
    }
}
