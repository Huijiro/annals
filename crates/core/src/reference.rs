//! Repo References, their Pins and Staleness (spec §4, ADR 0005).

use std::collections::HashMap;
use std::path::PathBuf;

use annals_git::{GitError, Repo};
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

const SCHEME: &str = "repo:";
const OPTIONS: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_FOOTNOTES)
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_TASKLISTS);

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
    /// `L10-40` or the anchor of a Markdown heading, which narrow what the reference is
    /// judged by. Anything else, such as a symbol name, is for navigation only.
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
    Parser::new_ext(body, OPTIONS)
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
    /// The part of the file that the reference is about, if it names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<PinPart>,
}

impl Pin {
    /// The path, with the part of the file if there is one.
    pub fn label(&self) -> String {
        match &self.part {
            Some(part) => format!("{}#{}", self.path, part.fragment),
            None => self.path.clone(),
        }
    }
}

/// Lines of a file, known by what they say rather than by where they are, so that edits
/// elsewhere in the file do not count.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PinPart {
    /// As the reference wrote it.
    pub fragment: String,
    pub lines: usize,
    /// The SHA-256 of those lines, without their trailing whitespace.
    pub hash: String,
}

/// What a fragment picks out of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part<'a> {
    /// Counted from 1, both ends included.
    Lines(usize, usize),
    Section(&'a str),
}

impl<'a> Part<'a> {
    fn parse(path: &str, fragment: &'a str) -> Option<Self> {
        if let Some(lines) = line_range(fragment) {
            return Some(lines);
        }
        let extension = path.rsplit_once('.')?.1;
        ["md", "mdx", "markdown"]
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
            .then_some(Self::Section(fragment))
    }

    /// The lines it covers in `text`, or `None` if there are none.
    fn of(self, text: &str) -> Option<Vec<&str>> {
        let part: Vec<&str> = match self {
            Self::Lines(first, last) => text
                .lines()
                .skip(first - 1)
                .take(last - first + 1)
                .collect(),
            Self::Section(anchor) => section(text, anchor)?.lines().collect(),
        };
        part.iter()
            .any(|line| !line.trim().is_empty())
            .then_some(part)
    }
}

/// `L10`, `L10-40` or `L10-L40`.
fn line_range(fragment: &str) -> Option<Part<'static>> {
    let number = |text: &str| text.parse::<usize>().ok().filter(|line| *line > 0);
    let range = fragment.strip_prefix('L')?;
    let (first, last) = match range.split_once('-') {
        Some((first, last)) => (
            number(first)?,
            number(last.strip_prefix('L').unwrap_or(last))?,
        ),
        None => (number(range)?, number(range)?),
    };
    (first <= last).then_some(Part::Lines(first, last))
}

/// A heading with everything up to the next one of its level or above, found by the anchor
/// GitHub gives it.
fn section<'t>(text: &'t str, anchor: &str) -> Option<&'t str> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut open: Option<(HeadingLevel, usize, String)> = None;
    let mut found: Option<(HeadingLevel, usize)> = None;
    for (event, range) in Parser::new_ext(text, OPTIONS).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                if let Some((_, start)) = found.filter(|(outer, _)| level <= *outer) {
                    return Some(&text[start..range.start]);
                }
                open = Some((level, range.start, String::new()));
            }
            Event::Text(part) | Event::Code(part) => {
                if let Some((_, _, title)) = &mut open {
                    title.push_str(&part);
                }
            }
            Event::End(TagEnd::Heading(_)) => {
                let Some((level, start, title)) = open.take() else {
                    continue;
                };
                let name = heading_anchor(&title);
                let count = seen.entry(name.clone()).or_default();
                let name = match *count {
                    0 => name,
                    count => format!("{name}-{count}"),
                };
                *count += 1;
                if found.is_none() && name == anchor {
                    found = Some((level, start));
                }
            }
            _ => {}
        }
    }
    found.map(|(_, start)| &text[start..])
}

fn heading_anchor(title: &str) -> String {
    title
        .trim()
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            '-' | '_' => Some(c),
            c => c.is_alphanumeric().then_some(c),
        })
        .collect()
}

fn hash_lines(lines: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for line in lines {
        hasher.update(line.trim_end().as_bytes());
        hasher.update(b"\n");
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The text of a file in the working tree; `None` if it is not text.
fn text_of(repo: &Repo, path: &str) -> Option<String> {
    std::fs::read_to_string(repo.root().join(path)).ok()
}

fn pin_part(repo: &Repo, reference: &RepoRef) -> Option<PinPart> {
    let fragment = reference.fragment.as_deref()?;
    let part = Part::parse(&reference.path, fragment)?;
    let text = text_of(repo, &reference.path)?;
    let lines = part.of(&text)?;
    Some(PinPart {
        fragment: fragment.to_owned(),
        lines: lines.len(),
        hash: hash_lines(&lines),
    })
}

/// Whether the file still says what the part said.
fn part_holds(repo: &Repo, path: &str, pinned: &PinPart) -> bool {
    let (Some(part), Some(text)) = (Part::parse(path, &pinned.fragment), text_of(repo, path))
    else {
        return false;
    };
    match part {
        // The lines may have shifted, so they are looked for everywhere.
        Part::Lines(..) => {
            let lines: Vec<&str> = text.lines().collect();
            pinned.lines > 0
                && lines
                    .windows(pinned.lines)
                    .any(|window| hash_lines(window) == pinned.hash)
        }
        Part::Section(_) => part
            .of(&text)
            .is_some_and(|lines| hash_lines(&lines) == pinned.hash),
    }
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

/// One Pin per distinct path, or part of one.
pub fn pin(repo: &Repo, references: &[RepoRef]) -> Result<Vec<Pin>, GitError> {
    let head = repo.head()?;
    let mut pins: Vec<Pin> = Vec::new();
    for reference in references {
        let part = pin_part(repo, reference);
        if pins
            .iter()
            .any(|pin| pin.path == reference.path && pin.part == part)
        {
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
            part,
        });
    }
    Ok(pins)
}

/// The Pin that a Repo Reference is judged by.
pub(crate) fn pin_of<'a>(pins: &'a [Pin], reference: &RepoRef) -> Option<&'a Pin> {
    let fragment = |pin: &'a Pin| pin.part.as_ref().map(|part| part.fragment.as_str());
    let on_path = || pins.iter().filter(|pin| pin.path == reference.path);
    on_path()
        .find(|pin| pin.part.is_some() && fragment(pin) == reference.fragment.as_deref())
        .or_else(|| on_path().find(|pin| pin.part.is_none()))
}

/// Compares a Pin with the working tree as it is now. Never changes the Pin.
pub fn staleness(repo: Option<&Repo>, pin: &Pin) -> Result<Staleness, GitError> {
    let Some(repo) = repo else {
        return Ok(Staleness::Unverifiable);
    };
    if let Some((target, hash)) = on_disk(repo, &pin.path)? {
        let same = target == pin.target && pin.hash.as_ref() == Some(&hash);
        let part_holds = || {
            let part = pin.part.as_ref().filter(|_| target == PinTarget::File);
            part.is_some_and(|part| part_holds(repo, &pin.path, part))
        };
        return Ok(if same || part_holds() {
            Staleness::Fresh
        } else {
            Staleness::Changed
        });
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
    fn fragments_name_lines_or_sections() {
        for (fragment, part) in [
            ("L10", Some(Part::Lines(10, 10))),
            ("L10-40", Some(Part::Lines(10, 40))),
            ("L10-L40", Some(Part::Lines(10, 40))),
            ("L0", None),
            ("L9-3", None),
            ("Login", None),
            ("verify", None),
        ] {
            assert_eq!(Part::parse("src/a.rs", fragment), part, "{fragment}");
        }
        let text = "# Top\nintro\n## Set up `it`!\nfirst\n### Deeper\nx\n## Other\ny\n\
                    ## Set up it\nsecond\n";
        assert_eq!(
            section(text, "set-up-it"),
            Some("## Set up `it`!\nfirst\n### Deeper\nx\n")
        );
        assert_eq!(section(text, "set-up-it-1"), Some("## Set up it\nsecond\n"));
        assert_eq!(section(text, "top"), Some(text));
        assert_eq!(section(text, "absent"), None);
        assert_eq!(Part::Lines(40, 50).of(text), None);
    }

    #[test]
    fn references_cannot_leave_the_repository() {
        for link in ["repo:", "repo:#L1", "repo:/etc/hostname", "repo:a/../../b"] {
            let error = repo_references(&format!("[x]({link})")).unwrap_err();
            assert_eq!(error.link, link);
        }
    }
}
