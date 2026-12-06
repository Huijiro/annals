//! The installed agent skill (spec §11): where it lives and the header that says which
//! version it is and whether it was edited since. `setup` installs it; the Brief says when
//! it has fallen behind.

use std::path::Path;

use sha2::{Digest, Sha256};

/// `.agents/skills/`, `.claude/skills/` and `.cursor/rules/`, relative to the repository root.
pub const AGENTS_SKILL: &str = ".agents/skills/mcp-docs/SKILL.md";
pub const CLAUDE_SKILL: &str = ".claude/skills/mcp-docs/SKILL.md";
pub const CURSOR_RULE: &str = ".cursor/rules/mcp-docs.mdc";
pub const LOCATIONS: [&str; 3] = [AGENTS_SKILL, CLAUDE_SKILL, CURSOR_RULE];

const HEADER_START: &str = "<!-- mcp-docs skill v";
const HASH_START: &str = ", sha256:";
const HEADER_END: &str = " -->";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub version: u32,
    /// Of the file without its header line, as it was installed.
    pub hash: String,
}

/// A skill file taken apart. Line endings are normalised, so that a checkout that converts
/// them does not look like an edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    pub header: Option<Header>,
    /// Everything but the header line.
    pub content: String,
}

impl Skill {
    pub fn parse(text: &str) -> Self {
        let mut header = None;
        let content = text
            .replace("\r\n", "\n")
            .split_inclusive('\n')
            .filter(|line| {
                if header.is_some() {
                    return true;
                }
                header = parse_header(line.trim_end());
                header.is_none()
            })
            .collect();
        Self { header, content }
    }

    /// Whether the file is not what was installed. One without a header was written by hand.
    pub fn edited(&self) -> bool {
        self.header
            .as_ref()
            .is_none_or(|header| header.hash != hash(&self.content))
    }
}

fn parse_header(line: &str) -> Option<Header> {
    let rest = line.strip_prefix(HEADER_START)?.strip_suffix(HEADER_END)?;
    let (version, hash) = rest.split_once(HASH_START)?;
    Some(Header {
        version: version.parse().ok()?,
        hash: hash.to_owned(),
    })
}

pub fn hash(content: &str) -> String {
    Sha256::digest(content.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `content` as it is installed: with its header after the frontmatter, which has to stay
/// first in the file.
pub fn stamp(content: &str, version: u32) -> String {
    let header = format!(
        "{HEADER_START}{version}{HASH_START}{}{HEADER_END}\n",
        hash(content)
    );
    let after_frontmatter = content
        .strip_prefix("---\n")
        .and_then(|rest| rest.find("\n---\n"))
        .map_or(0, |end| "---\n".len() + end + "\n---\n".len());
    let (frontmatter, body) = content.split_at(after_frontmatter);
    format!("{frontmatter}{header}{body}")
}

/// An installed skill that is older than `version`: where it is, and its version.
pub fn outdated(root: &Path, version: u32) -> Option<(&'static str, u32)> {
    LOCATIONS.into_iter().find_map(|location| {
        // A file that cannot be read says nothing about its version; `setup` reports why.
        let text = std::fs::read_to_string(root.join(location)).ok()?;
        let installed = Skill::parse(&text).header?.version;
        (installed < version).then_some((location, installed))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTENT: &str = "---\nname: x\n---\n\n# Body\n";

    #[test]
    fn a_stamped_skill_reads_back_as_unedited() {
        let stamped = stamp(CONTENT, 3);
        assert!(
            stamped.starts_with("---\nname: x\n---\n<!-- mcp-docs skill v3, sha256:"),
            "{stamped}"
        );
        let skill = Skill::parse(&stamped);
        assert_eq!(skill.content, CONTENT);
        assert_eq!(skill.header.as_ref().map(|header| header.version), Some(3));
        assert!(!skill.edited());
        assert!(!Skill::parse(&stamped.replace('\n', "\r\n")).edited());
        assert!(Skill::parse(&stamped.replace("# Body", "# Mine")).edited());
        assert!(Skill::parse(CONTENT).edited());
    }

    #[test]
    fn content_without_frontmatter_is_stamped_at_the_top() {
        let stamped = stamp("# Body\n", 1);
        assert!(stamped.starts_with("<!-- mcp-docs skill v1,"), "{stamped}");
        assert_eq!(Skill::parse(&stamped).content, "# Body\n");
    }

    #[test]
    fn only_an_older_installed_skill_is_outdated() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(outdated(root.path(), 2), None);
        let path = root.path().join(CLAUDE_SKILL);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, stamp(CONTENT, 1)).unwrap();
        assert_eq!(outdated(root.path(), 2), Some((CLAUDE_SKILL, 1)));
        assert_eq!(outdated(root.path(), 1), None);
        assert_eq!(outdated(root.path(), 0), None);
    }
}
