//! The managed line in the instruction file. A skill only loads when its description
//! matches, so this makes sure the memory is looked at.

use std::path::Path;

use anyhow::{Context as _, bail};

use super::{Plan, read_optional};

const START: &str = "<!-- mcp-docs:start -->";
const END: &str = "<!-- mcp-docs:end -->";
const LINE: &str = "This project keeps agent memory in mcp-docs; call `brief` at session start.";
const AGENTS: &str = "AGENTS.md";
const CLAUDE: &str = "CLAUDE.md";

pub fn plan(root: &Path, plan: &mut Plan) -> anyhow::Result<()> {
    let read =
        |name: &str| read_optional(&root.join(name)).with_context(|| format!("cannot read {name}"));
    let (agents, claude) = (read(AGENTS)?, read(CLAUDE)?);
    let one_file = agents.is_some()
        && claude.is_some()
        && matches!(
            (root.join(AGENTS).canonicalize(), root.join(CLAUDE).canonicalize()),
            (Ok(a), Ok(b)) if a == b
        );
    // Claude Code reads CLAUDE.md instead of AGENTS.md when both are there.
    let separate = agents.is_some()
        && !one_file
        && claude
            .as_deref()
            .is_some_and(|text| !text.contains("@AGENTS.md"));
    let marked = |text: &Option<String>| text.as_deref().is_some_and(|text| text.contains(START));
    let wants_agents = agents.is_some() || claude.is_none();
    let wants_claude = agents.is_none() && claude.is_some() || separate;
    for (name, text, wanted) in [
        (AGENTS, &agents, wants_agents),
        (
            CLAUDE,
            &claude,
            wants_claude || !one_file && marked(&claude),
        ),
    ] {
        if !wanted {
            continue;
        }
        if let Some(new) = with_block(text.as_deref()).with_context(|| name.to_owned())? {
            plan.file(root.join(name), new, text.is_some());
        }
    }
    Ok(())
}

/// The file with the managed block in it, or `None` if it already is.
fn with_block(text: Option<&str>) -> anyhow::Result<Option<String>> {
    let text = text.unwrap_or_default();
    let end_of_line = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let block = format!("{START}{end_of_line}{LINE}{end_of_line}{END}{end_of_line}");
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let at = |marker| lines.iter().position(|line| line.trim() == marker);
    let new = match (at(START), at(END)) {
        (Some(start), Some(end)) if start < end => {
            format!(
                "{}{block}{}",
                lines[..start].concat(),
                lines[end + 1..].concat()
            )
        }
        (None, None) => {
            let mut new = text.to_owned();
            if !new.is_empty() {
                if !new.ends_with('\n') {
                    new.push_str(end_of_line);
                }
                if !new.ends_with(&end_of_line.repeat(2)) {
                    new.push_str(end_of_line);
                }
            }
            new.push_str(&block);
            new
        }
        _ => bail!(
            "its mcp-docs markers do not pair up. Remove the stray {START} or {END} line and \
             run setup again"
        ),
    };
    Ok((new != text).then_some(new))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_marked_block_is_touched() {
        let added = with_block(Some("# Mine\nkeep")).unwrap().unwrap();
        assert_eq!(added, format!("# Mine\nkeep\n\n{START}\n{LINE}\n{END}\n"));
        assert_eq!(with_block(Some(&added)).unwrap(), None);
        let old = format!("before\n{START}\nold words\nmore\n{END}\nafter\n");
        assert_eq!(
            with_block(Some(&old)).unwrap().unwrap(),
            format!("before\n{START}\n{LINE}\n{END}\nafter\n")
        );
        let windows = with_block(Some("# Mine\r\n")).unwrap().unwrap();
        assert_eq!(
            windows,
            format!("# Mine\r\n\r\n{START}\r\n{LINE}\r\n{END}\r\n")
        );
        assert_eq!(
            with_block(None).unwrap().unwrap(),
            format!("{START}\n{LINE}\n{END}\n")
        );
        assert!(with_block(Some(START)).is_err());
        assert!(with_block(Some(&format!("{END}\n{START}\n"))).is_err());
    }
}
