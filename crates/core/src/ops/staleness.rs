//! Staleness at query time (spec §4, §7). It is never stored.

use std::collections::HashMap;

use annals_git::{GitError, Repo};

use super::Result;
use super::types::{ReferenceOutput, StalenessCounts, Warning, WarningCode};
use crate::document::Kind;
use crate::reference::{self, Pin, PinPart, PinTarget, Staleness};

/// What decides a Pin's Staleness.
type Key = (
    String,
    bool,
    Option<String>,
    Option<String>,
    Option<PinPart>,
);

fn key(pin: &Pin) -> Key {
    (
        pin.path.clone(),
        pin.target == PinTarget::Dir,
        pin.hash.clone(),
        pin.head.clone(),
        pin.part.clone(),
    )
}

/// The Staleness of a set of Pins against one checkout.
pub(super) struct Judged(HashMap<Key, Staleness>);

impl Judged {
    /// Judges each distinct Pin once, since every one costs a git command.
    pub async fn new(repo: &Repo, pins: impl IntoIterator<Item = &Pin>) -> Result<Self> {
        let distinct: HashMap<Key, Pin> = pins
            .into_iter()
            .map(|pin| (key(pin), pin.clone()))
            .collect();
        let repo = repo.clone();
        let judged = tokio::task::spawn_blocking(move || {
            distinct
                .into_iter()
                .map(|(key, pin)| Ok((key, reference::staleness(Some(&repo), &pin)?)))
                .collect::<std::result::Result<HashMap<_, _>, GitError>>()
        })
        .await??;
        Ok(Self(judged))
    }

    pub fn of(&self, pin: &Pin) -> Staleness {
        self.0
            .get(&key(pin))
            .cloned()
            .unwrap_or(Staleness::Unverifiable)
    }

    pub fn references(&self, pins: &[Pin]) -> Vec<ReferenceOutput> {
        pins.iter()
            .map(|pin| ReferenceOutput {
                path: pin.path.clone(),
                staleness: self.of(pin),
                pin: Some(pin.clone()),
            })
            .collect()
    }

    pub fn counts(&self, pins: &[Pin]) -> StalenessCounts {
        let mut counts = StalenessCounts::default();
        for pin in pins {
            match self.of(pin) {
                Staleness::Fresh => counts.fresh += 1,
                Staleness::Changed => counts.changed += 1,
                Staleness::Moved { .. } => counts.moved += 1,
                Staleness::Missing => counts.missing += 1,
                Staleness::Unverifiable => counts.unverifiable += 1,
            }
        }
        counts
    }
}

pub(super) fn is_stale(staleness: &Staleness) -> bool {
    matches!(
        staleness,
        Staleness::Changed | Staleness::Moved { .. } | Staleness::Missing
    )
}

/// "src/a.rs changed, src/b.rs moved to src/c.rs" for what is stale, or `None` if nothing is.
pub(super) fn stale_paths<'a>(
    references: impl IntoIterator<Item = (String, &'a Staleness)>,
) -> Option<String> {
    let stale: Vec<String> = references
        .into_iter()
        .filter_map(|(path, staleness)| match staleness {
            Staleness::Changed => Some(format!("{path} changed")),
            Staleness::Moved { to } => Some(format!("{path} moved to {}", to.display())),
            Staleness::Missing => Some(format!("{path} missing")),
            Staleness::Fresh | Staleness::Unverifiable => None,
        })
        .collect();
    (!stale.is_empty()).then(|| stale.join(", "))
}

/// Journal Entries record a moment and can never be re-pinned (spec §4), so their drift is
/// expected and nothing could clear a warning about it. Their Pins still show on `read`.
pub(super) fn tracks_staleness(kind: Kind) -> bool {
    kind != Kind::Journal
}

/// A removed Document cannot be revised or repinned either, so it gets no warning.
pub(super) fn stale_warning(
    kind: Kind,
    removed: bool,
    document: &str,
    references: &[ReferenceOutput],
) -> Option<Warning> {
    if removed || !tracks_staleness(kind) {
        return None;
    }
    let paths = stale_paths(
        references
            .iter()
            .map(|reference| (reference.label(), &reference.staleness)),
    )?;
    Some(Warning {
        code: WarningCode::Stale,
        message: format!(
            "{document} has stale Repo References: {paths}. Check them against the repository, \
             then revise the Document, or repin it if it still holds"
        ),
        document: Some(document.to_owned()),
    })
}
