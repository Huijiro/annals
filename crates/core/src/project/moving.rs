//! Moving a Project to another Store (spec §13): copy its objects, read them back, then hand
//! over with a create-only `moved` entry. That entry takes a number under the commit rule
//! like any other, so a concurrent writer either lands before it, and is copied too, or after
//! it, which replay does not allow.

use std::collections::{BTreeMap, HashSet};

use bytes::Bytes;
use ulid::Ulid;

use super::{
    COMMIT_ATTEMPTS, Checkout, Project, ProjectError, Result, SYNC_BATCH, WriteContext, view_files,
    view_path,
};
use crate::change::Change;
use crate::state::{Document, ProjectState};
use crate::store::{
    AppendOutcome, DocId, ENTRY_FORMAT, Entry, LAYOUT_VERSION, RemovedContent, RevId, Seq, Store,
    StoreError, StoreId,
};

#[derive(Debug, thiserror::Error)]
pub enum MoveError {
    #[error("the Project is already in Store {0}")]
    SameStore(StoreId),
    #[error(
        "there is nothing to move: the Project's Change Log is empty. Map the Project to the \
         other Store in the User Config instead"
    )]
    Empty,
    #[error(
        "Store {store} already has this Project: its Change Log entry {seq} is not part of the \
         log being moved. A move never merges two Change Logs, so nothing was handed over. Move \
         to a Store that has never held the Project"
    )]
    TargetHasProject { store: StoreId, seq: Seq },
    #[error(
        "the copy in Store {store} does not match: {what}. Do not remove the source; check both \
         Stores, then run the move again"
    )]
    Mismatch { store: StoreId, what: String },
    #[error("the Project has not moved away from this Store, so nothing of it is removed")]
    NotMoved,
}

/// A Project that another Store now holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handover {
    /// The `moved` entry in the Store the Project left.
    pub seq: Seq,
    /// How many Change Log entries the other Store holds of it, with their numbers.
    pub entries: u64,
    /// Revisions that were read back from the other Store and found the same.
    pub revisions: usize,
    pub checkpoints: usize,
    /// An earlier run had already handed over; this one only verified the copy again.
    pub resumed: bool,
}

/// How far the copy has come. It only lasts one run: a rerun reads everything again.
#[derive(Default)]
struct Copied {
    head: Option<Seq>,
    revisions: HashSet<(DocId, RevId)>,
    erased: HashSet<(DocId, RevId)>,
    checkpoints: HashSet<Seq>,
    /// The entry up to which the Current View of the target has been written.
    viewed: Option<Seq>,
}

impl Project {
    /// Moves the Project to the Store that `target` is open on. Running it again after an
    /// interruption carries on, whether or not the handover had happened.
    pub async fn move_to(&self, context: &WriteContext, target: &Project) -> Result<Handover> {
        let moved = self.hand_over(context, target).await;
        if moved.is_err() {
            // What has been copied stays, for the next run to go on from.
            let _ = target.store.publish().await;
        }
        moved
    }

    async fn hand_over(&self, context: &WriteContext, target: &Project) -> Result<Handover> {
        let to = target.store.id();
        if self.store.id() == to {
            return Err(MoveError::SameStore(to).into());
        }
        for store in [&self.store, &target.store] {
            writable(store.as_ref())?;
        }
        let checkout = Checkout::of(context.repo.clone(), Vec::new()).await?;
        let mut state = self.state.lock().await;
        let mut copied = Copied::default();
        for _ in 0..COMMIT_ATTEMPTS {
            match self.catch_up(&mut state).await {
                Ok(()) => {}
                Err(ProjectError::Moved { seq, to: moved }) if moved == to => {
                    return self.confirm(&state, target, seq).await;
                }
                Err(error) => return Err(error),
            }
            if state.head().is_none() {
                return Err(MoveError::Empty.into());
            }
            target
                .hold_writes(context, "moved here from another Store")
                .await?;
            self.copy(&mut state, target, &mut copied).await?;
            let seq = state.next_seq().ok_or(ProjectError::LogFull)?;
            // Entries beyond ours mean the target is already in use, as a Project of its own.
            if target.store.entry(&self.id, seq).await?.is_some() {
                return Err(MoveError::TargetHasProject { store: to, seq }.into());
            }
            // Others are only sent there once everything is there.
            target.store.publish().await?;
            let entry = Entry {
                format: ENTRY_FORMAT,
                seq,
                write_id: Ulid::generate(),
                change: Change::Moved { to },
                envelope: checkout.envelope(&context.author, None, false),
            };
            match self.store.append(&self.id, &entry, &[]).await? {
                AppendOutcome::SeqTaken => continue,
                AppendOutcome::Appended => {
                    return Ok(Handover {
                        seq,
                        entries: state.head().map_or(0, |head| head.0),
                        revisions: copied.revisions.len(),
                        checkpoints: copied.checkpoints.len(),
                        resumed: false,
                    });
                }
            }
        }
        Err(ProjectError::Contended(COMMIT_ATTEMPTS))
    }

    /// Deletes what the Store the Project left still holds of it, keeping the Change Log so
    /// that whoever comes here later is told where it went. Only after the handover.
    pub async fn remove_moved_content(&self) -> Result<RemovedContent> {
        match self.sync().await {
            Err(ProjectError::Moved { .. }) => Ok(self.store.remove_content(&self.id).await?),
            Ok(_) => Err(MoveError::NotMoved.into()),
            Err(error) => Err(error),
        }
    }

    /// Brings the target up to `state`, reading back everything it writes, and anything an
    /// earlier run left there. Only ever adds what the target lacks.
    async fn copy(
        &self,
        state: &mut ProjectState,
        target: &Project,
        copied: &mut Copied,
    ) -> Result<()> {
        let to = target.store.id();
        loop {
            let behind = state.head().map_or(0, |head| head.0) - copied.head.map_or(0, |at| at.0);
            if behind == 0 {
                break;
            }
            let limit = usize::try_from(behind).map_or(SYNC_BATCH, |behind| behind.min(SYNC_BATCH));
            let entries = self
                .store
                .entries_since(&self.id, copied.head, limit)
                .await?;
            if entries.is_empty() {
                return Err(ProjectError::MissingEntry(Seq(copied
                    .head
                    .map_or(0, |at| at.0)
                    + 1)));
            }
            for entry in &entries {
                let revision = match revision_of(entry) {
                    Some((doc, rev)) => self
                        .content_to_copy(state, doc, rev)
                        .await?
                        .map(|bytes| (doc, rev, bytes)),
                    None => None,
                };
                match target.store.entry(&self.id, entry.seq).await? {
                    Some(there) if there == *entry => {}
                    Some(_) => {
                        return Err(MoveError::TargetHasProject {
                            store: to,
                            seq: entry.seq,
                        }
                        .into());
                    }
                    None => {
                        let outcome = target
                            .store
                            .append(&self.id, entry, revision.as_slice())
                            .await?;
                        if outcome == AppendOutcome::SeqTaken {
                            return Err(MoveError::TargetHasProject {
                                store: to,
                                seq: entry.seq,
                            }
                            .into());
                        }
                        if target.store.entry(&self.id, entry.seq).await?.as_ref() != Some(entry) {
                            return Err(mismatch(to, format!("Change Log entry {}", entry.seq)));
                        }
                    }
                }
                if let Some((doc, rev, bytes)) = revision {
                    let there = target.store.revision(&self.id, doc, rev).await?;
                    if there.as_ref() != Some(&bytes) {
                        return Err(mismatch(to, format!("Revision {rev} of Document {doc}")));
                    }
                    copied.revisions.insert((doc, rev));
                }
                copied.head = Some(entry.seq);
            }
        }
        self.copy_erasures(state, target, copied).await?;
        self.copy_checkpoints(target, copied).await?;
        self.copy_views(state, target, copied).await
    }

    /// The bytes of a Revision the log names, or `None` for one that has been erased, which
    /// is never carried over even if its object is still there.
    async fn content_to_copy(
        &self,
        state: &mut ProjectState,
        doc: DocId,
        rev: RevId,
    ) -> Result<Option<Bytes>> {
        if erased(state, doc, rev) {
            return Ok(None);
        }
        if let Some(bytes) = self.store.revision(&self.id, doc, rev).await? {
            return Ok(Some(bytes));
        }
        // Someone may have erased it since this run last looked.
        self.catch_up(state).await?;
        if erased(state, doc, rev) {
            Ok(None)
        } else {
            Err(ProjectError::MissingRevision { doc, rev })
        }
    }

    /// An erasure committed after its Revision was copied, by this run or an earlier one,
    /// applies to the copy too.
    async fn copy_erasures(
        &self,
        state: &ProjectState,
        target: &Project,
        copied: &mut Copied,
    ) -> Result<()> {
        for document in state.documents() {
            for record in document.revisions.iter().filter(|r| r.erased.is_some()) {
                let id = (document.id, record.rev);
                if !copied.erased.insert(id) {
                    continue;
                }
                target.store.erase_revision(&self.id, id.0, id.1).await?;
                if target.store.revision(&self.id, id.0, id.1).await?.is_some() {
                    return Err(mismatch(
                        target.store.id(),
                        format!("erased Revision {} is still there", id.1),
                    ));
                }
                copied.revisions.remove(&id);
            }
        }
        Ok(())
    }

    async fn copy_checkpoints(&self, target: &Project, copied: &mut Copied) -> Result<()> {
        for seq in self.store.checkpoints(&self.id).await? {
            // One beyond what has been copied would describe entries the target lacks.
            if Some(seq) > copied.head || copied.checkpoints.contains(&seq) {
                continue;
            }
            // A sweep may delete surplus Checkpoints while we look.
            let Some(bytes) = self.store.checkpoint(&self.id, seq).await? else {
                continue;
            };
            target
                .store
                .put_checkpoint(&self.id, seq, bytes.clone())
                .await?;
            if target.store.checkpoint(&self.id, seq).await? != Some(bytes) {
                return Err(mismatch(target.store.id(), format!("Checkpoint {seq}")));
            }
            copied.checkpoints.insert(seq);
        }
        Ok(())
    }

    /// A fresh Current View of what changed since the last pass; of everything on the first.
    /// Names the Documents no longer go by are cleared, as an earlier run may have written
    /// them.
    async fn copy_views(
        &self,
        state: &ProjectState,
        target: &Project,
        copied: &mut Copied,
    ) -> Result<()> {
        if target.writes_views() {
            let changed = state
                .documents()
                .filter(|document| document.entries.last().copied() > copied.viewed);
            for document in changed {
                let current = view_files(document);
                let stale = former_views(state, document, &current);
                target.write_views(document, &stale, &current).await?;
            }
        }
        copied.viewed = copied.head;
        Ok(())
    }

    /// Verifies a handover that already happened, writing nothing: the target is
    /// authoritative now, and may have gone on, including erasing what was copied.
    async fn confirm(
        &self,
        state: &ProjectState,
        target: &Project,
        moved: Seq,
    ) -> Result<Handover> {
        let to = target.store.id();
        target.sync_readable().await?;
        let theirs = target.state().await;
        let head = state.head().map_or(0, |head| head.0);
        let mut at = None;
        let mut revisions = 0;
        while at.map_or(0, |at: Seq| at.0) < head {
            let entries = self.store.entries_since(&self.id, at, SYNC_BATCH).await?;
            let Some(last) = entries.last() else {
                return Err(ProjectError::MissingEntry(Seq(head)));
            };
            at = Some(last.seq);
            for entry in entries.iter().filter(|entry| entry.seq.0 <= head) {
                if target.store.entry(&self.id, entry.seq).await?.as_ref() != Some(entry) {
                    return Err(mismatch(to, format!("Change Log entry {}", entry.seq)));
                }
                let Some((doc, rev)) = revision_of(entry) else {
                    continue;
                };
                if erased(state, doc, rev) || erased(&theirs, doc, rev) {
                    continue;
                }
                let there = target.store.revision(&self.id, doc, rev).await?;
                // The source's copy may already be gone, if removing it was interrupted.
                let here = self.store.revision(&self.id, doc, rev).await?;
                if there.is_none() || here.is_some() && here != there {
                    return Err(mismatch(to, format!("Revision {rev} of Document {doc}")));
                }
                revisions += 1;
            }
        }
        Ok(Handover {
            seq: moved,
            entries: head,
            revisions,
            checkpoints: 0,
            resumed: true,
        })
    }
}

fn writable(store: &dyn Store) -> Result<()> {
    if store.read_only() {
        return Err(StoreError::NewerLayout {
            found: store.layout_version(),
            supported: LAYOUT_VERSION,
        }
        .into());
    }
    Ok(())
}

fn revision_of(entry: &Entry) -> Option<(DocId, RevId)> {
    entry.change.doc().zip(entry.change.revision())
}

fn erased(state: &ProjectState, doc: DocId, rev: RevId) -> bool {
    state
        .document(doc)
        .is_some_and(|document| document.erased(rev).is_some())
}

/// Current View paths the Document may have had and does not have now, leaving those under
/// a Slug another Document holds.
fn former_views(
    state: &ProjectState,
    document: &Document,
    current: &BTreeMap<String, RevId>,
) -> BTreeMap<String, RevId> {
    document
        .slugs()
        .filter(|slug| {
            state
                .by_slug(document.kind, slug)
                .is_none_or(|holder| holder.id == document.id)
        })
        .flat_map(|slug| {
            document
                .revisions
                .iter()
                .map(|record| (view_path(document.kind, slug, record.rev), record.rev))
        })
        .filter(|(path, _)| !current.contains_key(path))
        .collect()
}

fn mismatch(store: StoreId, what: String) -> ProjectError {
    MoveError::Mismatch { store, what }.into()
}
