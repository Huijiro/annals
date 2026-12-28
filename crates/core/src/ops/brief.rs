//! The Brief: a small summary of a Project's memory for the start of a session. It lists
//! Documents rather than including their text.

use std::cmp::Reverse;
use std::path::PathBuf;

use annals_git::Repo;

use super::Result;
use super::engine::Engine;
use super::queries::name_of;
use super::staleness::{Judged, stale_paths, tracks_staleness};
use super::types::{BriefRequest, BriefResponse, Counts, Warning, WarningCode};
use crate::document::{AdrStatus, DocRef, Kind, slugify};
use crate::skill;
use crate::state::{Document, ProjectState, RevisionRecord};

/// The most Markdown a Brief holds, in bytes.
pub const BRIEF_LIMIT: usize = 2048;
const LINE_LIMIT: usize = 160;
const RECENT_ENTRIES: usize = 5;
/// Other Journals whose latest Entry is shown.
const OTHER_JOURNALS: usize = 5;
/// Room kept in each section for the line saying how much was left out.
const OVERFLOW_ROOM: usize = 80;
const FOOTER: &str = "\nUse `search` to find Documents and `read` to open one.\n";

struct Section {
    heading: String,
    lines: Vec<String>,
    /// How to see what did not fit.
    rest: &'static str,
}

impl Engine {
    pub async fn brief(&self, roots: &[PathBuf], request: BriefRequest) -> Result<BriefResponse> {
        let skill_version = self.settings.skill_version;
        let mut session = self.session(roots, request.repo_path.as_deref()).await?;
        session.catch_up_to_read(false).await?;
        let state = session.handle.project.state().await;
        let branch = current_branch(&session.repo).await?;

        let live: Vec<&Document> = state
            .documents()
            .filter(|document| document.removed.is_none())
            .collect();
        let judged = Judged::new(
            &session.repo,
            live.iter().flat_map(|document| &document.pins),
        )
        .await?;

        let mut sections = Vec::new();
        let journal = branch
            .as_deref()
            .and_then(slugify)
            .and_then(|slug| state.by_slug(Kind::Journal, &slug));
        if let Some(journal) = journal {
            let mut lines = Vec::new();
            let kept = journal.revisions.iter().rev();
            for record in kept
                .filter(|record| record.erased.is_none())
                .take(RECENT_ENTRIES)
            {
                let entry = session
                    .handle
                    .project
                    .read_synced(&DocRef::Id(journal.id), Some(record.rev), None)
                    .await?;
                lines.push(format!(
                    "- {} {}",
                    entry.envelope.at.strftime("%Y-%m-%d %H:%MZ"),
                    title_line(&entry.body)
                ));
            }
            sections.push(Section {
                heading: format!("## Recent in {}", name_of(journal)),
                lines,
                rest: "`history` of the Journal",
            });
        }

        // What happened on other branches, which a session that starts a new one knows nothing of.
        let mut others: Vec<(&Document, &RevisionRecord)> = live
            .iter()
            .filter(|document| document.kind == Kind::Journal)
            .filter(|document| journal.is_none_or(|journal| journal.id != document.id))
            .filter_map(|document| {
                let mut newest = document.revisions.iter().rev();
                Some((*document, newest.find(|record| record.erased.is_none())?))
            })
            .collect();
        others.sort_by_key(|(_, record)| Reverse(record.seq));
        let mut lines = Vec::new();
        for (document, record) in others.into_iter().take(OTHER_JOURNALS) {
            let entry = session
                .handle
                .project
                .read_synced(&DocRef::Id(document.id), Some(record.rev), None)
                .await?;
            lines.push(format!(
                "- {} {}: {}",
                entry.envelope.at.strftime("%Y-%m-%d"),
                name_of(document),
                title_line(&entry.body)
            ));
        }
        sections.push(Section {
            heading: "## Latest in other Journals".to_owned(),
            lines,
            rest: "`search` with kinds [\"journal\"]",
        });

        let mut accepted: Vec<&&Document> = live
            .iter()
            .filter(|document| {
                document.adr_status == Some(AdrStatus::Accepted)
                    && state.superseded_by(document.id).is_empty()
            })
            .collect();
        accepted.sort_by_key(|document| Reverse(document.current));
        sections.push(Section {
            heading: "## Accepted ADRs".to_owned(),
            lines: accepted
                .iter()
                .map(|document| format!("- {}: {}", name_of(document), document.title))
                .collect(),
            rest: "`search` with statuses [\"accepted\"]",
        });

        let stale: Vec<String> = live
            .iter()
            .filter(|document| state.superseded_by(document.id).is_empty())
            .filter(|document| tracks_staleness(document.kind))
            .filter_map(|document| {
                let references = judged.references(&document.pins);
                let paths = stale_paths(
                    references
                        .iter()
                        .map(|reference| (reference.label(), &reference.staleness)),
                )?;
                Some(format!("- {}: {paths}", name_of(document)))
            })
            .collect();
        let counts = count(&live, stale.len());
        if counts.stale > 0 {
            session.warn(Warning::new(
                WarningCode::Stale,
                format!(
                    "{} Document(s) have stale Repo References. Check them before relying on \
                     them; `search` with stale_only lists them",
                    counts.stale
                ),
            ));
        }
        sections.push(Section {
            heading: "## Stale references".to_owned(),
            lines: stale,
            rest: "`search` with stale_only",
        });

        let mut top = header(&session, &state, branch.as_deref(), &live);
        if let Some(version) = skill_version
            && let Some(note) = skill_note(&session.repo, version).await?
        {
            top.push_str(&format!("{}\n", clip(&note)));
        }
        let brief = compose(&top, sections);
        Ok(BriefResponse {
            meta: session.meta(state.head()),
            branch,
            brief,
            counts,
        })
    }
}

async fn current_branch(repo: &Repo) -> Result<Option<String>> {
    let repo = repo.clone();
    Ok(tokio::task::spawn_blocking(move || repo.current_branch()).await??)
}

/// One line when the installed agent skill is older than the one this binary installs.
async fn skill_note(repo: &Repo, version: u32) -> Result<Option<String>> {
    let root = repo.root().to_owned();
    let found = tokio::task::spawn_blocking(move || skill::outdated(&root, version)).await?;
    Ok(found.map(|(location, installed)| {
        format!("Skill v{installed} at {location} is older than v{version}: run `annals setup`")
    }))
}

fn header(
    session: &super::engine::Session,
    state: &ProjectState,
    branch: Option<&str>,
    live: &[&Document],
) -> String {
    let project = session.handle.project.id();
    let mut text = format!("{}\n", clip(&format!("# Brief: {project}")));
    let branch = branch.unwrap_or("none (detached HEAD)");
    let as_of = state
        .head()
        .map_or_else(|| "empty".to_owned(), |seq| format!("as of entry {seq}"));
    text.push_str(&format!(
        "{}\n",
        clip(&format!("Branch: {branch} · {as_of}"))
    ));
    if live.is_empty() {
        text.push_str(
            "\nNo Documents yet. Record decisions with `create` (kind adr) and progress with \
             `append_journal`.\n",
        );
        return text;
    }
    let of = |kind| live.iter().filter(|document| document.kind == kind).count();
    let statuses: Vec<String> = [
        AdrStatus::Proposed,
        AdrStatus::Accepted,
        AdrStatus::Rejected,
        AdrStatus::Deprecated,
    ]
    .into_iter()
    .filter_map(|status| {
        let count = live
            .iter()
            .filter(|document| document.adr_status == Some(status))
            .count();
        (count > 0).then(|| format!("{count} {status}"))
    })
    .collect();
    let adrs = if statuses.is_empty() {
        String::new()
    } else {
        format!(" ({})", statuses.join(", "))
    };
    text.push_str(&format!(
        "Docs: {} · ADRs: {}{adrs} · Journals: {}\n",
        of(Kind::Doc),
        of(Kind::Adr),
        of(Kind::Journal),
    ));
    text
}

fn count(live: &[&Document], stale: usize) -> Counts {
    let of = |kind| live.iter().filter(|document| document.kind == kind).count();
    Counts {
        docs: of(Kind::Doc),
        adrs: of(Kind::Adr),
        journals: of(Kind::Journal),
        stale,
    }
}

/// Fits the sections into the limit, taking a line from each in turn so that a long section
/// cannot crowd the others out.
fn compose(header: &str, sections: Vec<Section>) -> String {
    let sections: Vec<Section> = sections
        .into_iter()
        .filter(|section| !section.lines.is_empty())
        .map(|section| Section {
            heading: clip(&section.heading),
            lines: section.lines.iter().map(|line| clip(line)).collect(),
            rest: section.rest,
        })
        .collect();
    let mut used = header.len()
        + FOOTER.len()
        + sections
            .iter()
            .map(|section| section.heading.len() + 2 + OVERFLOW_ROOM)
            .sum::<usize>();
    let mut taken = vec![0; sections.len()];
    let mut full = vec![false; sections.len()];
    let mut grew = true;
    while grew {
        grew = false;
        for ((section, taken), full) in sections.iter().zip(&mut taken).zip(&mut full) {
            let Some(line) = section.lines.get(*taken).filter(|_| !*full) else {
                continue;
            };
            if used + line.len() + 1 > BRIEF_LIMIT {
                *full = true;
                continue;
            }
            used += line.len() + 1;
            *taken += 1;
            grew = true;
        }
    }
    let mut text = header.to_owned();
    for (section, taken) in sections.iter().zip(taken) {
        text.push_str(&format!("\n{}\n", section.heading));
        for line in &section.lines[..taken] {
            text.push_str(line);
            text.push('\n');
        }
        let left = section.lines.len() - taken;
        if left > 0 {
            text.push_str(&format!("- …{left} more: {}\n", section.rest));
        }
    }
    text.push_str(FOOTER);
    text
}

/// The first line of a Journal Entry that says something, without its heading marks.
fn title_line(body: &str) -> &str {
    body.lines()
        .map(|line| line.trim().trim_start_matches(['#', '-', '*', '>']).trim())
        .find(|line| !line.is_empty())
        .unwrap_or("(empty)")
}

fn clip(line: &str) -> String {
    if line.len() <= LINE_LIMIT {
        return line.to_owned();
    }
    let end = line.floor_char_boundary(LINE_LIMIT - '…'.len_utf8());
    format!("{}…", &line[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(count: usize, text: &str) -> Section {
        Section {
            heading: "## Section".to_owned(),
            lines: (0..count).map(|n| format!("- {n} {text}")).collect(),
            rest: "`search`",
        }
    }

    #[test]
    fn a_brief_stays_within_its_limit_and_gives_every_section_room() {
        let long = "é".repeat(500);
        let text = compose(
            "# Brief\n",
            vec![section(100, &long), section(100, "short"), section(2, "x")],
        );
        assert!(text.len() <= BRIEF_LIMIT, "{}", text.len());
        assert!(
            text.contains("- 0 é") && text.contains("- 5 short"),
            "{text}"
        );
        assert!(text.contains("- 1 x"));
        assert!(text.contains("more: `search`"));
        assert!(text.ends_with(FOOTER));
    }
}
