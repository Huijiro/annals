//! The short Markdown version of each response, for the text of an MCP result and for a
//! terminal.

use std::fmt::Write as _;

use super::staleness::stale_paths;
use super::types::{
    BriefResponse, HistoryItem, HistoryResponse, ImportResponse, LogResponse, Meta, MoveResponse,
    Operation, ReadResponse, SearchResponse, StalenessCounts, WriteResponse,
};

pub trait Markdown {
    fn meta(&self) -> &Meta;

    /// Everything but the warnings, for a caller that shows those somewhere else.
    fn content(&self) -> String;

    fn markdown(&self) -> String {
        with_warnings(self.content(), self.meta())
    }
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

/// One change on one line. `document` names what changed, where that is not already said.
fn change(item: &HistoryItem, document: Option<&str>) -> String {
    let operation = match item.operation {
        Operation::Create => "create",
        Operation::Revise => "revise",
        Operation::AppendJournal => "append",
        Operation::SetAdrStatus => "status",
        Operation::Repin => "repin",
        Operation::Remove => "remove",
        Operation::Restore => "restore",
        Operation::Erased => "erased",
        Operation::Moved => "moved",
    };
    let mut text = format!("entry {} · {operation}", item.seq);
    if let Some(document) = document {
        let _ = write!(text, " {document}");
    }
    let _ = write!(
        text,
        " by {} at {:.0}",
        item.envelope.author.name, item.envelope.at
    );
    if let Some(branch) = &item.envelope.branch {
        let _ = write!(text, " on {branch}");
    }
    if let Some(imported) = &item.envelope.imported {
        let _ = write!(text, " · imported from {}", imported.path);
    }
    if let Some(revision) = item.revision {
        let _ = write!(text, " · revision {revision}");
    }
    if let Some(detail) = &item.detail {
        let _ = write!(text, " · {detail}");
    }
    if let Some(seq) = item.erased {
        let _ = write!(text, " · content erased in entry {seq}");
    }
    text
}

impl Markdown for SearchResponse {
    fn meta(&self) -> &Meta {
        &self.meta
    }

    fn content(&self) -> String {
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
        text
    }
}

impl Markdown for ReadResponse {
    fn meta(&self) -> &Meta {
        &self.meta
    }

    fn content(&self) -> String {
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
        if let Some(erased) = &self.erased {
            let _ = write!(
                text,
                "\n\nErased in Change Log entry {} by {} at {:.0}",
                erased.seq, erased.by.name, erased.at
            );
            if let Some(reason) = &erased.reason {
                let _ = write!(text, ": {reason}");
            }
            text.push_str(
                "\nThe content of this Revision is destroyed; `history` lists the others.\n",
            );
            return text;
        }
        let _ = write!(text, "\n\n---\n\n{}\n", self.body.trim_end());
        text
    }
}

impl Markdown for HistoryResponse {
    fn meta(&self) -> &Meta {
        &self.meta
    }

    fn content(&self) -> String {
        let mut text = format!("{}\n\n{}\n\n", header(&self.meta), self.document);
        for item in &self.changes {
            let _ = writeln!(text, "- {}", change(item, None));
        }
        if let Some(cursor) = &self.next_cursor {
            let _ = writeln!(text, "\nOlder changes: pass cursor {cursor:?}.");
        }
        text
    }
}

impl Markdown for LogResponse {
    fn meta(&self) -> &Meta {
        &self.meta
    }

    fn content(&self) -> String {
        let mut text = format!("{}\n\n", header(&self.meta));
        if self.changes.is_empty() {
            text.push_str("Nothing in the Change Log yet.\n");
        }
        for item in &self.changes {
            let _ = writeln!(text, "- {}", change(&item.change, Some(&item.document)));
        }
        if let Some(cursor) = &self.next_cursor {
            let _ = writeln!(text, "\nOlder changes: pass cursor {cursor:?}.");
        }
        text
    }
}

impl Markdown for BriefResponse {
    fn meta(&self) -> &Meta {
        &self.meta
    }

    fn content(&self) -> String {
        self.brief.clone()
    }
}

impl Markdown for WriteResponse {
    fn meta(&self) -> &Meta {
        &self.meta
    }

    fn content(&self) -> String {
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
        if let Some(erased) = self.erased {
            let _ = write!(text, "\nErased Revision {erased}: its content is destroyed");
        }
        let _ = writeln!(text, "\nCurrent Revision: {}", self.current_revision);
        text
    }
}

impl Markdown for ImportResponse {
    fn meta(&self) -> &Meta {
        &self.meta
    }

    fn content(&self) -> String {
        let mut text = format!(
            "{}\n\n{} {} file(s){}\n",
            header(&self.meta),
            if self.dry_run {
                "Would import"
            } else {
                "Imported"
            },
            self.documents.len(),
            if self.dry_run {
                ". Nothing was written"
            } else {
                ""
            }
        );
        // Writing to a String cannot fail.
        for item in &self.documents {
            let _ = write!(
                text,
                "\n- {} → {} \"{}\"",
                item.source, item.document, item.title
            );
            if let Some(status) = item.status {
                let _ = write!(text, " [{status}]");
            }
            for alias in &item.aliases {
                let _ = write!(text, " · alias {alias}");
            }
            if let Some(older) = &item.supersedes {
                let _ = write!(text, " · supersedes {older}");
            }
            for link in &item.links {
                let _ = write!(text, "\n  - link {} → {}", link.from, link.to);
            }
            for note in &item.notes {
                let _ = write!(text, "\n  - note: {note}");
            }
        }
        if !self.skipped.is_empty() {
            text.push_str("\n\nSkipped:\n");
            for skipped in &self.skipped {
                let _ = write!(text, "\n- {}: {}", skipped.source, skipped.reason);
            }
        }
        if !self.removed.is_empty() {
            let _ = write!(
                text,
                "\n\n{}: {}",
                if self.dry_run {
                    "Would remove"
                } else {
                    "Removed, for you to commit"
                },
                self.removed.join(", ")
            );
        }
        text.push('\n');
        text
    }
}

impl Markdown for MoveResponse {
    fn meta(&self) -> &Meta {
        &self.meta
    }

    fn content(&self) -> String {
        let mut text = format!(
            "{}\n\nMoved from {} to the Store {:?} at {}\n",
            header(&self.meta),
            self.from.url,
            self.name,
            self.meta.store.url
        );
        let _ = writeln!(
            text,
            "{}Verified {} Change Log entries, {} Revision(s) and {} Checkpoint(s). The old \
             Change Log ends with `moved` in entry {}",
            if self.resumed {
                "An earlier run had already handed over. "
            } else {
                ""
            },
            self.entries,
            self.revisions,
            self.checkpoints,
            self.moved_entry
        );
        match &self.removed {
            Some(removed) => {
                let _ = writeln!(
                    text,
                    "Removed from the old Store: {} Revision(s), {} Checkpoint(s) and {} Current \
                     View file(s). Its Change Log stays, to tell other machines where the \
                     Project went",
                    removed.revisions, removed.checkpoints, removed.views
                );
            }
            None => text.push_str("The old Store keeps its copy; --remove-source deletes it\n"),
        }
        text
    }
}
