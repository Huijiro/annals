//! The short Markdown version of each response, for the text of an MCP result and for a
//! terminal.

use std::fmt::Write as _;

use super::staleness::stale_paths;
use super::types::{
    BriefResponse, HistoryResponse, Meta, Operation, ReadResponse, SearchResponse, StalenessCounts,
    WriteResponse,
};

pub trait Markdown {
    fn markdown(&self) -> String;
}

fn header(meta: &Meta) -> String {
    let as_of = meta
        .as_of
        .map_or_else(|| "empty".to_owned(), |seq| format!("as of entry {seq}"));
    format!("Project {} · {as_of}", meta.project)
}

fn with_warnings(mut text: String, meta: &Meta) -> String {
    if !meta.warnings.is_empty() {
        text.truncate(text.trim_end().len());
        text.push('\n');
        for warning in &meta.warnings {
            // Writing to a String cannot fail.
            let _ = write!(text, "\n> Warning: {}", warning.message);
        }
        text.push('\n');
    }
    text
}

fn staleness(counts: StalenessCounts) -> String {
    let stale: Vec<String> = [
        (counts.changed, "changed"),
        (counts.moved, "moved"),
        (counts.missing, "missing"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, state)| format!("{count} {state}"))
    .collect();
    if stale.is_empty() {
        String::new()
    } else {
        format!(" [references: {}]", stale.join(", "))
    }
}

impl Markdown for SearchResponse {
    fn markdown(&self) -> String {
        let mut text = format!("{}\n\n", header(&self.meta));
        if self.results.is_empty() {
            text.push_str("Nothing found.\n");
        }
        for row in &self.results {
            let _ = write!(text, "- {} — {}", row.document, row.title);
            if let Some(status) = row.status {
                let _ = write!(text, " ({status})");
            }
            if row.superseded {
                text.push_str(" (superseded)");
            }
            if row.removed {
                text.push_str(" (removed)");
            }
            if let Some(entry) = row.entry {
                let _ = write!(text, " · entry {entry}");
            }
            let _ = writeln!(text, "{}", staleness(row.staleness));
            if !row.snippet.is_empty() {
                let _ = writeln!(text, "  {}", row.snippet);
            }
        }
        if let Some(cursor) = &self.next_cursor {
            let _ = writeln!(text, "\nMore results: pass cursor {cursor:?}.");
        }
        with_warnings(text, &self.meta)
    }
}

impl Markdown for ReadResponse {
    fn markdown(&self) -> String {
        let mut text = format!(
            "{}\n\n# {}\n\n{} · id {}\nRevision {}",
            header(&self.meta),
            self.title,
            self.document,
            self.id,
            self.revision
        );
        if self.revision == self.current_revision {
            text.push_str(" (current)");
        } else {
            let _ = write!(text, " (current is {})", self.current_revision);
        }
        if let Some(status) = self.status {
            let _ = write!(text, " · {status}");
        }
        if !self.superseded_by.is_empty() {
            let newer: Vec<String> = self.superseded_by.iter().map(ToString::to_string).collect();
            let _ = write!(text, "\nSuperseded by {}", newer.join(", "));
        }
        if let Some(reason) = &self.removed {
            let _ = write!(text, "\nRemoved: {reason}");
        }
        if let Some(paths) = stale_paths(
            self.references
                .iter()
                .map(|reference| (reference.path.as_str(), &reference.staleness)),
        ) {
            let _ = write!(text, "\nStale references: {paths}");
        }
        let _ = write!(text, "\n\n---\n\n{}\n", self.body.trim_end());
        with_warnings(text, &self.meta)
    }
}

impl Markdown for HistoryResponse {
    fn markdown(&self) -> String {
        let mut text = format!("{}\n\n{}\n\n", header(&self.meta), self.document);
        for item in &self.changes {
            let operation = match item.operation {
                Operation::Create => "create",
                Operation::Revise => "revise",
                Operation::AppendJournal => "append",
                Operation::SetAdrStatus => "status",
                Operation::Repin => "repin",
                Operation::Remove => "remove",
                Operation::Restore => "restore",
            };
            let _ = write!(
                text,
                "- entry {} · {operation} by {} at {:.0}",
                item.seq, item.envelope.author.name, item.envelope.at
            );
            if let Some(branch) = &item.envelope.branch {
                let _ = write!(text, " on {branch}");
            }
            if let Some(revision) = item.revision {
                let _ = write!(text, " · revision {revision}");
            }
            if let Some(detail) = &item.detail {
                let _ = write!(text, " · {detail}");
            }
            text.push('\n');
        }
        if let Some(cursor) = &self.next_cursor {
            let _ = writeln!(text, "\nOlder changes: pass cursor {cursor:?}.");
        }
        with_warnings(text, &self.meta)
    }
}

impl Markdown for BriefResponse {
    fn markdown(&self) -> String {
        with_warnings(self.brief.clone(), &self.meta)
    }
}

impl Markdown for WriteResponse {
    fn markdown(&self) -> String {
        let mut text = format!(
            "{}\n\nCommitted entry {}: {} (id {})",
            header(&self.meta),
            self.committed,
            self.document,
            self.id
        );
        if let Some(status) = self.status {
            let _ = write!(text, " · {status}");
        }
        if self.removed {
            text.push_str(" · removed");
        }
        let _ = writeln!(text, "\nCurrent Revision: {}", self.current_revision);
        with_warnings(text, &self.meta)
    }
}
