//! Installing and upgrading the agent skill, in each agent folder the repository has.

use std::io;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use mcp_docs_core::skill::{AGENTS_SKILL, CLAUDE_SKILL, CURSOR_RULE, Header, Skill, hash, stamp};

use super::{Plan, read_optional};

/// Raise it with every change to the skill, so that the Brief notices older installs.
pub const VERSION: u32 = 1;
const SKILL: &str = include_str!("../../skill/SKILL.md");

/// Where the skill goes and what it says there: every agent folder there is, or
/// `.agents/skills` if there is none, and `.claude/skills` whenever Claude Code is used,
/// since it reads no other folder.
fn targets(root: &Path, claude: bool) -> Vec<(&'static str, String)> {
    // A checkout may convert line endings.
    let skill = SKILL.replace("\r\n", "\n");
    let has = |folder: &str| root.join(folder).is_dir();
    let (agents, own, cursor) = (
        has(".agents/skills"),
        has(".claude/skills"),
        has(".cursor/rules"),
    );
    let mut targets = Vec::new();
    if agents || !(own || cursor) {
        targets.push((AGENTS_SKILL, skill.clone()));
    }
    if (own || claude) && !(agents && same(root, ".agents/skills", ".claude/skills")) {
        targets.push((CLAUDE_SKILL, skill.clone()));
    }
    if cursor {
        targets.push((CURSOR_RULE, cursor_rule(&skill)));
    }
    targets
}

/// Whether two folders are one, as when one is a symlink to the other.
fn same(root: &Path, a: &str, b: &str) -> bool {
    match (root.join(a).canonicalize(), root.join(b).canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// The skill as a Cursor rule that is pulled in when its description matches.
fn cursor_rule(skill: &str) -> String {
    let (frontmatter, body) = skill
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .unwrap_or(("", skill));
    let description = frontmatter
        .lines()
        .find(|line| line.starts_with("description:"))
        .unwrap_or("description: mcp-docs project memory");
    format!("---\n{description}\nalwaysApply: false\n---\n{body}")
}

fn beside(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".new");
    PathBuf::from(name)
}

pub fn plan(root: &Path, claude: bool, plan: &mut Plan) -> anyhow::Result<()> {
    for (location, content) in targets(root, claude) {
        install(root, location, &content, plan)
            .with_context(|| format!("cannot install the skill at {location}"))?;
    }
    Ok(())
}

fn install(root: &Path, location: &str, content: &str, plan: &mut Plan) -> io::Result<()> {
    let path = root.join(location);
    let wanted = stamp(content, VERSION);
    let Some(text) = read_optional(&path)? else {
        plan.file(path, wanted, false);
        return Ok(());
    };
    let installed = Skill::parse(&text);
    if installed == Skill::parse(&wanted) {
        return Ok(());
    }
    let header = installed.header.as_ref();
    if let Some(version) = header.map(|header| header.version)
        && version > VERSION
    {
        plan.note(format!(
            "{location} is v{version}, newer than this mcp-docs ships (v{VERSION}); left alone"
        ));
        return Ok(());
    }
    if !installed.edited() {
        plan.file(path, wanted, true);
        return Ok(());
    }
    let current = Header {
        version: VERSION,
        hash: hash(content),
    };
    if header == Some(&current) {
        plan.note(format!(
            "{location} has your edits, and there is nothing newer"
        ));
        return Ok(());
    }
    let new = beside(&path);
    let written = read_optional(&new)?;
    if written.as_deref().map(Skill::parse) != Some(Skill::parse(&wanted)) {
        plan.file(new, wanted, written.is_some());
    }
    plan.pending(format!(
        "{location} was edited, so skill v{VERSION} is in {location}.new. Merge it into your \
         file, taking its header line, then delete the .new file"
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_skill_is_short_and_has_its_frontmatter() {
        assert!(SKILL.lines().count() <= 150, "{}", SKILL.lines().count());
        assert!(SKILL.starts_with("---\nname: mcp-docs\ndescription: "));
        let rule = cursor_rule(SKILL);
        assert!(rule.starts_with("---\ndescription: "), "{rule}");
        assert!(
            rule.contains("\nalwaysApply: false\n---\n\n# mcp-docs"),
            "{rule}"
        );
    }
}
