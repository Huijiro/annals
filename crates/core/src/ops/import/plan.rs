//! What a batch of read files becomes: the Slug each takes, which ADR records that it
//! supersedes which, and the order they must be written in (ADR 0003).

use std::collections::{BTreeMap, BTreeSet};

use super::source::{Draft, Mention, Named, number_of};
use crate::document::{AdrStatus, Kind, Slug, slugify};
use crate::state::ProjectState;
use crate::store::DocId;

/// A file that an earlier run imported, and whose Document is still there.
#[derive(Debug)]
pub(super) struct Earlier {
    pub path: String,
    pub doc: DocId,
}

/// The ADR that a new one supersedes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Older {
    Existing(DocId),
    /// One of this batch, by its place in the plan.
    Planned(usize),
}

#[derive(Debug)]
pub(super) struct Planned {
    pub draft: Draft,
    pub slug: Slug,
    pub aliases: Vec<Slug>,
    pub status: Option<AdrStatus>,
    pub supersedes: Option<Older>,
}

/// The names that are spoken for.
struct Names<'a> {
    state: &'a ProjectState,
    batch: BTreeSet<(Kind, Slug)>,
}

impl Names<'_> {
    fn free(&self, kind: Kind, slug: &Slug) -> bool {
        self.state.by_slug(kind, slug).is_none() && !self.batch.contains(&(kind, slug.clone()))
    }

    /// The Slug the file should have if it is free, else one that tells it apart: an ADR by
    /// its number, another file by the folders it is in, and failing those a counter.
    fn claim(&mut self, draft: &Draft) -> Slug {
        let mut wanted = vec![draft.slug.clone()];
        if draft.kind == Kind::Adr {
            wanted.extend(draft.alias.clone());
        } else {
            let mut folders: Vec<&str> = draft.path.split('/').collect();
            folders.pop();
            let mut name = draft.slug.to_string();
            while let Some(folder) = folders.pop() {
                name = format!("{folder}-{name}");
                wanted.extend(slugify(&name));
            }
        }
        let slug = wanted
            .into_iter()
            .find(|slug| self.free(draft.kind, slug))
            .unwrap_or_else(|| self.counted(draft.kind, &draft.slug));
        self.batch.insert((draft.kind, slug.clone()));
        slug
    }

    fn counted(&self, kind: Kind, base: &Slug) -> Slug {
        (2_u64..)
            .filter_map(|count| {
                let suffix = format!("-{count}");
                let keep = base.as_str().len().min(Slug::MAX_LEN - suffix.len());
                let stem = base.as_str()[..keep].trim_end_matches('-');
                Slug::new(format!("{stem}{suffix}")).ok()
            })
            .find(|slug| self.free(kind, slug))
            // There are more counters than Documents.
            .unwrap_or_else(|| base.clone())
    }
}

/// Which ADR a mention means.
#[derive(Debug, Clone, Copy)]
enum Found {
    Batch(usize),
    Earlier(DocId),
    Nothing,
}

struct Known<'a> {
    drafts: &'a [Draft],
    earlier: &'a [Earlier],
    state: &'a ProjectState,
}

impl Known<'_> {
    fn is_adr(&self, doc: DocId) -> bool {
        self.state
            .document(doc)
            .is_some_and(|document| document.kind == Kind::Adr)
    }

    fn find(&self, from: &str, mention: &Mention) -> Found {
        let adrs = self
            .drafts
            .iter()
            .enumerate()
            .filter(|(_, draft)| draft.kind == Kind::Adr)
            .map(|(index, draft)| (draft.path.as_str(), Found::Batch(index)))
            .chain(
                self.earlier
                    .iter()
                    .filter(|earlier| self.is_adr(earlier.doc))
                    .map(|earlier| (earlier.path.as_str(), Found::Earlier(earlier.doc))),
            );
        match &mention.to {
            Named::Path(path) => adrs
                .into_iter()
                .find(|(of, _)| of == path)
                .map_or(Found::Nothing, |(_, found)| found),
            Named::Number(number) => {
                let numbered: Vec<_> = adrs
                    .filter(|(path, _)| number_of(path) == Some(*number))
                    .collect();
                let folder =
                    |path: &str| path.rsplit_once('/').map(|(folder, _)| folder.to_owned());
                let near: Vec<_> = numbered
                    .iter()
                    .filter(|(path, _)| folder(path) == folder(from))
                    .collect();
                match (near.as_slice(), numbered.as_slice()) {
                    ([(_, found)], _) | ([], [(_, found)]) => *found,
                    _ => Found::Nothing,
                }
            }
        }
    }
}

/// For each ADR of the batch, the one it supersedes. An ADR records only one, and never one
/// that leads back to itself.
fn supersessions(known: &Known<'_>, notes: &mut [Vec<String>]) -> Vec<Option<Older>> {
    let drafts = known.drafts;
    let mut claimed: Vec<BTreeSet<Older>> = vec![BTreeSet::new(); drafts.len()];
    for (index, draft) in drafts.iter().enumerate() {
        for mention in &draft.stated.supersedes {
            match known.find(&draft.path, mention) {
                Found::Batch(older) if older != index => {
                    claimed[index].insert(Older::Planned(older));
                }
                Found::Earlier(doc) => {
                    claimed[index].insert(Older::Existing(doc));
                }
                _ => notes[index].push(format!(
                    "it supersedes {:?}, which is not an ADR of this import or an earlier one",
                    mention.written
                )),
            }
        }
        for mention in &draft.stated.superseded_by {
            match known.find(&draft.path, mention) {
                Found::Batch(newer) if newer != index => {
                    claimed[newer].insert(Older::Planned(index));
                }
                Found::Earlier(_) => notes[index].push(format!(
                    "it is superseded by {:?}, which was imported before it and can no longer \
                     record that",
                    mention.written
                )),
                _ => notes[index].push(format!(
                    "it is superseded by {:?}, which is not an ADR of this import",
                    mention.written
                )),
            }
        }
    }

    let mut chosen: Vec<Option<Older>> = vec![None; drafts.len()];
    for (newer, olders) in claimed.iter().enumerate() {
        let name = |older: Older| match older {
            Older::Planned(index) => drafts[index].path.clone(),
            Older::Existing(doc) => doc.to_string(),
        };
        // Those of this batch come first, the latest ahead.
        let mut first = None;
        for &older in olders.iter().rev() {
            if first.is_some() {
                notes[newer].push(format!(
                    "an ADR records only one that it supersedes, so {} is left out",
                    name(older)
                ));
            } else if leads_to(&chosen, older, newer) {
                notes[newer].push(format!(
                    "superseding {} would close a circle, so that is left out",
                    name(older)
                ));
            } else {
                first = Some(older);
            }
        }
        chosen[newer] = first;
    }
    chosen
}

/// Whether following what is superseded from `from` arrives at `to`.
fn leads_to(chosen: &[Option<Older>], mut from: Older, to: usize) -> bool {
    while let Older::Planned(index) = from {
        if index == to {
            return true;
        }
        match chosen[index] {
            Some(next) => from = next,
            None => return false,
        }
    }
    false
}

fn standing(
    draft: &Draft,
    superseded: bool,
    supersedes: bool,
    notes: &mut Vec<String>,
) -> AdrStatus {
    let stated = &draft.stated;
    if stated.superseded && !superseded {
        notes.push(
            "it is superseded, but no ADR of this import records that, so it is imported as \
             deprecated"
                .to_owned(),
        );
        return AdrStatus::Deprecated;
    }
    if let Some(status) = stated.status {
        if supersedes && status == AdrStatus::Proposed {
            notes.push(
                "it is still proposed, so what it supersedes does not count as superseded yet"
                    .to_owned(),
            );
        }
        return status;
    }
    let unread = stated
        .unknown
        .as_ref()
        .map(|written| format!("its status {written:?} is not one of ours"));
    if superseded || supersedes {
        if !stated.superseded {
            let why = if superseded {
                "another ADR supersedes it"
            } else {
                "it supersedes another"
            };
            notes.push(format!(
                "{}, and {why}, so it is imported as accepted",
                unread.unwrap_or_else(|| "it states no status".to_owned())
            ));
        }
        return AdrStatus::Accepted;
    }
    notes.push(format!(
        "{}, so it is imported as proposed",
        unread.unwrap_or_else(|| "it states no status".to_owned())
    ));
    AdrStatus::Proposed
}

/// Plans the files, which come in path order. The plan is in the order to write it: every ADR
/// after the one it supersedes.
pub(super) fn plan(
    mut drafts: Vec<Draft>,
    earlier: &[Earlier],
    state: &ProjectState,
) -> Vec<Planned> {
    let mut notes: Vec<Vec<String>> = drafts
        .iter_mut()
        .map(|draft| std::mem::take(&mut draft.notes))
        .collect();
    let chosen = supersessions(
        &Known {
            drafts: &drafts,
            earlier,
            state,
        },
        &mut notes,
    );
    let superseded: BTreeSet<usize> = chosen
        .iter()
        .filter_map(|older| match older {
            Some(Older::Planned(index)) => Some(*index),
            _ => None,
        })
        .collect();

    let mut names = Names {
        state,
        batch: BTreeSet::new(),
    };
    let slugs: Vec<Slug> = drafts.iter().map(|draft| names.claim(draft)).collect();
    let mut planned: BTreeMap<usize, Planned> = BTreeMap::new();
    for (index, draft) in drafts.into_iter().enumerate() {
        let mut notes = std::mem::take(&mut notes[index]);
        let slug = slugs[index].clone();
        if slug != draft.slug {
            notes.push(format!("the Slug {} is taken", draft.slug));
        }
        let mut aliases = Vec::new();
        if let Some(alias) = draft.alias.clone().filter(|alias| *alias != slug) {
            if names.free(draft.kind, &alias) {
                names.batch.insert((draft.kind, alias.clone()));
                aliases.push(alias);
            } else {
                notes.push(format!("the alias {alias} is taken, so it is left out"));
            }
        }
        let status = (draft.kind == Kind::Adr).then(|| {
            standing(
                &draft,
                superseded.contains(&index),
                chosen[index].is_some(),
                &mut notes,
            )
        });
        let draft = Draft { notes, ..draft };
        planned.insert(
            index,
            Planned {
                draft,
                slug,
                aliases,
                status,
                supersedes: chosen[index],
            },
        );
    }
    in_writing_order(planned)
}

fn in_writing_order(mut waiting: BTreeMap<usize, Planned>) -> Vec<Planned> {
    // Where each file ended up.
    let mut placed: BTreeMap<usize, usize> = BTreeMap::new();
    let mut ordered: Vec<Planned> = Vec::with_capacity(waiting.len());
    let paths: Vec<usize> = waiting.keys().copied().collect();
    for index in paths {
        // The ADR and those under it that are still to be placed, newest first.
        let mut chain = Vec::new();
        let mut next = Some(index);
        while let Some(index) = next.filter(|index| !placed.contains_key(index)) {
            let Some(found) = waiting.remove(&index) else {
                break;
            };
            next = match found.supersedes {
                Some(Older::Planned(older)) => Some(older),
                _ => None,
            };
            chain.push((index, found));
        }
        for (index, mut found) in chain.into_iter().rev() {
            if let Some(Older::Planned(older)) = found.supersedes {
                found.supersedes = placed.get(&older).copied().map(Older::Planned);
            }
            placed.insert(index, ordered.len());
            ordered.push(found);
        }
    }
    ordered
}
