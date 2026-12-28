//! The Store Backend kept in a branch of a git repository, with the layout that folders and
//! buckets have (ADR 0010).
//!
//! An append is one commit holding the Revisions, the log entry and the Current View, and a push
//! that only succeeds if the branch has not moved. So the remote is up to date whenever a write
//! has succeeded, and never shows half of one. Reads come from a bare copy on this machine.

use std::collections::{BTreeSet, HashSet};
use std::env;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime};

use annals_git::{Base, FileChange, Mirror, MirrorLock, PushOutcome};
use async_trait::async_trait;
use bytes::Bytes;
use object_store::path::Path as Key;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::object::{
    CHECKPOINT_SUFFIX, Committed, MARKER, Marker, checkpoint_key, current_key, decode,
    decode_entry, encode, is_view_path, log_key, owning_project, parse_marker, parse_revision_key,
    project_key, relative, revision_key,
};
use super::types::{
    AppendAtomicity, AppendOutcome, CHECKPOINTS_KEPT, Capabilities, CurrentViewChange,
    CurrentViewSupport, DocId, Entry, LAYOUT_VERSION, ProjectId, RemovedContent, Result, RevId,
    Seq, StoreError, StoreId, SweepReport,
};
use super::{Batch, Store};
use crate::index::sqlite::cache_root;

/// Not `main`, so that a repository that already has a use can also hold a Store.
const DEFAULT_BRANCH: &str = "annals";
const SCHEMES: [&str; 3] = ["git+ssh://", "git+https://", "git+file://"];
/// What the branch may hold at its root. History is only ever rewritten when nothing else is.
const OURS: [&str; 2] = [MARKER, "projects"];
/// Every lost push means that another writer got through.
const PUSH_ATTEMPTS: u32 = 40;
const PUSH_BACKOFF: Duration = Duration::from_millis(20);
const PUSH_BACKOFF_MAX: Duration = Duration::from_secs(1);
/// Who commits what no one person wrote.
const COMMITTER: (&str, &str) = ("annals", "annals@localhost");

/// Where a git Store is: `git+<url>`, with the branch as the fragment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLocation {
    /// As git takes it.
    remote: String,
    branch: String,
}

impl GitLocation {
    /// Whether a Store URL is of a git Store.
    pub fn is_git(url: &str) -> bool {
        SCHEMES.iter().any(|scheme| url.starts_with(scheme))
    }

    pub fn parse(url: &str) -> Result<Self> {
        let invalid = |reason: &str| StoreError::InvalidUrl {
            // It may hold a password.
            url: url.split('@').next_back().unwrap_or_default().to_owned(),
            reason: reason.to_owned(),
        };
        if !Self::is_git(url) {
            return Err(invalid("use git+ssh://, git+https:// or git+file://"));
        }
        let (url, branch) = match url.split_once('#') {
            Some((url, branch)) => (url, branch),
            None => (url, DEFAULT_BRANCH),
        };
        let remote = url.trim_start_matches("git+").to_owned();
        let (scheme, rest) = remote
            .split_once("://")
            .ok_or_else(|| invalid("it names no repository"))?;
        let authority = rest.split('/').next().unwrap_or_default();
        if let Some((user, _)) = authority.rsplit_once('@')
            && (user.contains(':') || scheme == "https")
        {
            return Err(invalid(
                "credentials are never written in a config. Leave them out: git's own credential \
                 helper or your ssh key is used",
            ));
        }
        if scheme == "file" && !rest.starts_with('/') {
            return Err(invalid(
                "give an absolute path: git+file:///path/to/repo.git",
            ));
        }
        if rest.trim_matches('/').is_empty() || remote.contains(char::is_whitespace) {
            return Err(invalid("it names no repository"));
        }
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/');
        let valid = branch.chars().all(plain)
            && !branch.contains("..")
            && !branch.ends_with(".lock")
            && branch.split('/').all(|part| {
                !part.is_empty() && !part.starts_with(['.', '-']) && !part.ends_with('.')
            });
        if !valid {
            return Err(invalid("the branch after # is not a plain branch name"));
        }
        Ok(Self {
            remote,
            branch: branch.to_owned(),
        })
    }

    /// Accepts what people have at hand too: a clone URL, `git@host:path` or a local path.
    pub fn from_clone_url(text: &str, branch: Option<&str>) -> Result<Self> {
        let text = text.trim();
        let known = ["ssh://", "https://", "file://"];
        let mut url = if Self::is_git(text) {
            text.to_owned()
        } else if known.iter().any(|scheme| text.starts_with(scheme)) {
            format!("git+{text}")
        } else if Path::new(text).is_absolute() {
            format!("git+file://{text}")
        } else if let Some((host, path)) = text
            .split_once(':')
            .filter(|(host, path)| !host.contains('/') && !path.starts_with("//"))
        {
            format!("git+ssh://{host}/{}", path.trim_start_matches('/'))
        } else {
            return Err(StoreError::InvalidUrl {
                url: text.to_owned(),
                reason: "give the repository's clone URL, or an absolute path".to_owned(),
            });
        };
        if let Some(branch) = branch {
            url.truncate(url.find('#').unwrap_or(url.len()));
            url = format!("{url}#{branch}");
        }
        Self::parse(&url)
    }

    /// The URL to write in the User Config.
    pub fn url(&self) -> String {
        if self.branch == DEFAULT_BRANCH {
            format!("git+{}", self.remote)
        } else {
            format!("git+{}#{}", self.remote, self.branch)
        }
    }

    /// The name of this machine's copy, which says nothing about the repository.
    fn directory(&self) -> String {
        let digest = Sha256::digest(format!("{}\n{}", self.remote, self.branch));
        digest[..16].iter().fold(String::new(), |mut name, byte| {
            let _ = write!(name, "{byte:02x}");
            name
        }) + ".git"
    }
}

/// Where this machine keeps its copies of git Stores: `<cache>/annals/git/`.
pub fn default_mirrors() -> Option<PathBuf> {
    cache_root(env::var_os("XDG_CACHE_HOME"), env::home_dir()).map(|cache| cache.join("annals/git"))
}

#[derive(Debug)]
pub struct GitBackend {
    shared: Arc<Shared>,
    marker: Marker,
}

#[derive(Debug)]
struct Shared {
    mirror: Mirror,
    /// The commit that reads are answered from. It is kept here rather than asked of the
    /// copy, which other processes move too.
    tip: Mutex<Option<String>>,
    /// Set while writes are held back, which are then commits that only `tip` leads to.
    held: Mutex<Option<Held>>,
}

#[derive(Debug, Clone)]
struct Held {
    /// Where the remote's branch was when holding began.
    from: String,
    batch: Batch,
    /// Whether history is to be dropped as well.
    forget: bool,
}

/// What a change to the branch comes to, once the branch is known.
enum Step<T> {
    Done(T),
    Commit {
        changes: Vec<FileChange>,
        message: String,
        author: (String, String),
        /// Drop the history as well.
        forget: bool,
        then: T,
    },
}

impl Shared {
    fn tip(&self) -> Option<String> {
        self.tip
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_tip(&self, tip: Option<String>) {
        *self.tip.lock().unwrap_or_else(PoisonError::into_inner) = tip;
    }

    fn fetch(&self, lock: &MirrorLock) -> Result<Option<String>> {
        let tip = self.mirror.fetch(lock)?;
        self.set_tip(tip.clone());
        Ok(tip)
    }

    fn held(&self) -> MutexGuard<'_, Option<Held>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Pushes what the held commits come to, as one. Whatever comes of it, nothing is held afterwards.
    fn publish(&self) -> Result<()> {
        let lock = self.mirror.lock()?;
        let Some(held) = self.held().take() else {
            return Ok(());
        };
        let Some(tip) = self.tip().filter(|tip| *tip != held.from) else {
            return Ok(());
        };
        let base = if held.forget {
            Base::FilesOf(&tip)
        } else {
            Base::FilesOnto(&tip, &held.from)
        };
        let author = (held.batch.author.0.as_str(), held.batch.author.1.as_str());
        let made = self
            .mirror
            .commit(&lock, base, &[], author, &held.batch.message);
        let tip = match made {
            Ok(commit) => commit.unwrap_or(tip),
            Err(error) => {
                self.set_tip(None);
                return Err(error.into());
            }
        };
        let pushed = self.mirror.push(&lock, &tip, Some(&held.from));
        if !matches!(pushed, Ok(PushOutcome::Accepted)) {
            // The connection may have broken after the push arrived.
            self.set_tip(None);
            let now = self.fetch(&lock);
            if now.ok().flatten().as_deref() != Some(tip.as_str()) {
                return Err(match pushed {
                    Err(error) => error.into(),
                    Ok(_) => StoreError::Unsupported(format!(
                        "another writer pushed to the branch {} meanwhile, so none of this was \
                         written. Run it again",
                        self.mirror.branch()
                    )),
                });
            }
        }
        self.set_tip(Some(tip));
        if held.forget {
            self.mirror.forget_unreachable(&lock)?;
        }
        Ok(())
    }

    /// Fetches, for a branch that has to be there. While writes are held, the branch is what
    /// they have made of it.
    fn refresh(&self) -> Result<String> {
        if self.held().is_some()
            && let Some(tip) = self.tip()
        {
            return Ok(tip);
        }
        let lock = self.mirror.lock()?;
        self.fetch(&lock)?.ok_or_else(|| self.gone())
    }

    fn known(&self) -> Result<String> {
        match self.tip() {
            Some(tip) => Ok(tip),
            None => self.refresh(),
        }
    }

    fn gone(&self) -> StoreError {
        StoreError::NotFound(format!(
            "the branch {} of the Store's git repository",
            self.mirror.branch()
        ))
    }

    /// Reads a file that is never changed once written, so the copy is only brought up to date
    /// when it is not there yet.
    fn read(&self, key: &Key) -> Result<Option<Bytes>> {
        let tip = self.known()?;
        // An erasure elsewhere may have taken the commit from the copy.
        if let Ok(Some(found)) = self.mirror.read(&tip, key.as_ref()) {
            return Ok(Some(found.into()));
        }
        let now = self.refresh()?;
        Ok(self.mirror.read(&now, key.as_ref())?.map(Bytes::from))
    }

    /// The keys under a prefix as of `tip`.
    fn list(&self, tip: &str, prefix: &Key) -> Result<Vec<Key>> {
        self.mirror
            .list(tip, prefix.as_ref())?
            .into_iter()
            .map(|path| {
                Key::parse(&path).map_err(|error| StoreError::InvalidKey {
                    reason: error.to_string(),
                    key: path,
                })
            })
            .collect()
    }

    /// Commits and pushes what `plan` makes of the branch, planning again whenever another
    /// writer has moved it.
    fn change<T>(&self, plan: impl Fn(Option<&str>) -> Result<Step<T>>) -> Result<T> {
        let lock = self.mirror.lock()?;
        let mut tip = match self.tip() {
            Some(tip) => Some(tip),
            None => self.fetch(&lock)?,
        };
        for attempt in 1..=PUSH_ATTEMPTS {
            let (changes, message, author, forget, then) = match plan(tip.as_deref())? {
                Step::Done(done) => return Ok(done),
                Step::Commit {
                    changes,
                    message,
                    author,
                    forget,
                    then,
                } => (changes, message, author, forget, then),
            };
            let base = match &tip {
                None => Base::Nothing,
                Some(tip) if forget => {
                    self.check_ours(tip)?;
                    Base::FilesOf(tip)
                }
                Some(tip) => Base::Commit(tip),
            };
            let author = (author.0.as_str(), author.1.as_str());
            let Some(commit) = self
                .mirror
                .commit(&lock, base, &changes, author, &message)?
            else {
                return Ok(then);
            };
            if let Some(held) = self.held().as_mut() {
                held.forget |= forget;
                self.set_tip(Some(commit));
                return Ok(then);
            }
            match self.mirror.push(&lock, &commit, tip.as_deref()) {
                Ok(PushOutcome::Accepted) => {
                    self.set_tip(Some(commit));
                    if forget {
                        self.mirror.forget_unreachable(&lock)?;
                    }
                    return Ok(then);
                }
                Ok(PushOutcome::Behind) => {
                    if attempt > 1 {
                        thread::sleep(backoff(attempt));
                    }
                }
                Err(error) => {
                    // The connection may have broken after the push arrived.
                    if self.fetch(&lock).ok().flatten().as_deref() == Some(commit.as_str()) {
                        if forget {
                            self.mirror.forget_unreachable(&lock)?;
                        }
                        return Ok(then);
                    }
                    return Err(error.into());
                }
            }
            tip = self.fetch(&lock)?;
        }
        Err(StoreError::Unsupported(format!(
            "other writers kept pushing to the branch {} first, {PUSH_ATTEMPTS} times over. \
             Retry in a moment",
            self.mirror.branch()
        )))
    }

    /// Forgetting history must not take anything along that annals did not put there.
    fn check_ours(&self, tip: &str) -> Result<()> {
        match self
            .mirror
            .top_level(tip)?
            .into_iter()
            .find(|name| !OURS.contains(&name.as_str()))
        {
            None => Ok(()),
            Some(other) => Err(StoreError::Unsupported(format!(
                "the branch {} also holds {other:?}, which annals did not write. Destroying \
                 content means rewriting the branch without its history, so move that elsewhere \
                 first",
                self.mirror.branch()
            ))),
        }
    }
}

fn backoff(attempt: u32) -> Duration {
    // Writers that lost together must not come back together.
    let spread = 50 + u32::from(Uuid::new_v4().as_bytes()[0]) % 100;
    (PUSH_BACKOFF * attempt * spread / 100).min(PUSH_BACKOFF_MAX)
}

fn committer() -> (String, String) {
    (COMMITTER.0.to_owned(), COMMITTER.1.to_owned())
}

fn put(key: &Key, bytes: &[u8]) -> FileChange {
    FileChange::Put {
        path: key.to_string(),
        bytes: bytes.to_vec(),
    }
}

fn delete(key: &Key) -> FileChange {
    FileChange::Delete {
        path: key.to_string(),
    }
}

fn view_changes(project: &ProjectId, view: &[CurrentViewChange]) -> Result<Vec<FileChange>> {
    view.iter()
        .map(|change| {
            let key = current_key(project, change.path())?;
            Ok(match change {
                CurrentViewChange::Put { bytes, .. } => put(&key, bytes),
                CurrentViewChange::Delete { .. } => delete(&key),
            })
        })
        .collect()
}

fn checkpoint_seq(prefix: &Key, key: &Key) -> Option<Seq> {
    Seq::from_key(relative(prefix, key)?.strip_suffix(CHECKPOINT_SUFFIX)?)
}

async fn blocking<T: Send + 'static>(
    task: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(task)
        .await
        .map_err(|error| StoreError::Backend(Box::new(error)))?
}

impl GitBackend {
    /// Opens the Store at `location`, keeping this machine's copy under `mirrors`. A branch
    /// that is not there is created with `create`, and `None` without it.
    pub async fn open(
        location: &GitLocation,
        mirrors: &Path,
        create: bool,
    ) -> Result<Option<Self>> {
        let location = location.clone();
        let directory = mirrors.join(location.directory());
        blocking(move || {
            let shared = Shared {
                mirror: Mirror::open(directory, location.remote, location.branch)?,
                tip: Mutex::default(),
                held: Mutex::default(),
            };
            let marker = shared.open_marker(create)?;
            Ok(marker.map(|marker| Self {
                shared: Arc::new(shared),
                marker,
            }))
        })
        .await
    }

    /// Checks that this user may push, which opening a Store that exists does not show.
    pub async fn check_push(&self) -> Result<()> {
        let shared = self.shared.clone();
        blocking(move || Ok(shared.mirror.check_push(&shared.refresh()?)?)).await
    }

    fn writable(&self) -> Result<()> {
        if self.read_only() {
            return Err(StoreError::NewerLayout {
                found: self.marker.layout_version,
                supported: LAYOUT_VERSION,
            });
        }
        Ok(())
    }
}

impl Shared {
    fn open_marker(&self, create: bool) -> Result<Option<Marker>> {
        let key = Key::from(MARKER);
        let found = {
            let lock = self.mirror.lock()?;
            self.fetch(&lock)?
        };
        if let Some(tip) = &found
            && let Some(bytes) = self.mirror.read(tip, MARKER)?
        {
            return parse_marker(&bytes).map(Some);
        }
        if !create {
            return Ok(None);
        }
        let marker = Marker {
            store_id: StoreId(Uuid::new_v4()),
            layout_version: LAYOUT_VERSION,
        };
        let encoded = encode(&key, &marker)?;
        self.change(|tip| {
            if let Some(tip) = tip {
                // Another creator won; its Store ID is the Store's.
                if let Some(bytes) = self.mirror.read(tip, MARKER)? {
                    return parse_marker(&bytes).map(|theirs| Step::Done(Some(theirs)));
                }
                return Err(StoreError::Unsupported(format!(
                    "the branch {} already holds something other than a Store. Use a branch \
                     that does not exist yet, by adding #<branch> to the URL",
                    self.mirror.branch()
                )));
            }
            Ok(Step::Commit {
                changes: vec![put(&key, &encoded)],
                message: "Create the Store".to_owned(),
                author: committer(),
                forget: false,
                then: Some(marker),
            })
        })
    }
}

#[async_trait]
impl Store for GitBackend {
    fn id(&self) -> StoreId {
        self.marker.store_id
    }

    fn layout_version(&self) -> u32 {
        self.marker.layout_version
    }

    fn read_only(&self) -> bool {
        self.marker.layout_version > LAYOUT_VERSION
    }

    /// Refusing a push that is behind is what git does everywhere, so there is nothing to find
    /// out. Whether this user may push is [`GitBackend::check_push`]'s to say, since it takes a
    /// round trip.
    async fn probe(&self) -> Result<Capabilities> {
        self.writable()?;
        Ok(Capabilities {
            append_atomicity: AppendAtomicity::SingleStep,
            current_view: CurrentViewSupport::ClientWrites,
            fast_sync: true,
            verified: None,
        })
    }

    async fn append(
        &self,
        project: &ProjectId,
        entry: &Entry,
        revisions: &[(DocId, RevId, Bytes)],
    ) -> Result<AppendOutcome> {
        self.append_with_view(project, entry, revisions, &[]).await
    }

    async fn append_with_view(
        &self,
        project: &ProjectId,
        entry: &Entry,
        revisions: &[(DocId, RevId, Bytes)],
        view: &[CurrentViewChange],
    ) -> Result<AppendOutcome> {
        self.writable()?;
        let key = log_key(project, entry.seq)?;
        if entry.seq < Seq::FIRST {
            return Err(StoreError::InvalidKey {
                key: key.to_string(),
                reason: format!("the Change Log starts at {}", Seq::FIRST),
            });
        }
        let mut files = view_changes(project, view)?;
        for (doc, rev, body) in revisions {
            files.push(put(&revision_key(project, *doc, *rev)?, body));
        }
        files.push(put(&key, &encode(&key, entry)?));
        let write_id = entry.write_id;
        // Titles and Slugs stay out of it: an erasure rewrites the branch, but others may have
        // been told of its commits.
        let message = format!("{project} #{}", entry.seq);
        let author = &entry.envelope.author;
        let author = (author.name.clone(), author.email.clone());
        let shared = self.shared.clone();
        blocking(move || {
            shared.change(|tip| {
                if let Some(tip) = tip
                    && let Some(bytes) = shared.mirror.read(tip, key.as_ref())?
                {
                    let committed: Committed = decode(&key, &bytes)?;
                    return Ok(Step::Done(if committed.write_id == write_id {
                        AppendOutcome::Appended
                    } else {
                        AppendOutcome::SeqTaken
                    }));
                }
                if tip.is_none() {
                    return Err(shared.gone());
                }
                Ok(Step::Commit {
                    changes: files.clone(),
                    message: message.clone(),
                    author: author.clone(),
                    forget: false,
                    then: AppendOutcome::Appended,
                })
            })
        })
        .await
    }

    async fn hold_writes(&self, batch: Batch) -> Result<()> {
        self.writable()?;
        let shared = self.shared.clone();
        blocking(move || {
            if shared.held().is_none() {
                let from = shared.refresh()?;
                *shared.held() = Some(Held {
                    from,
                    batch,
                    forget: false,
                });
            }
            Ok(())
        })
        .await
    }

    async fn publish(&self) -> Result<()> {
        let shared = self.shared.clone();
        blocking(move || shared.publish()).await
    }

    async fn entry(&self, project: &ProjectId, seq: Seq) -> Result<Option<Entry>> {
        let key = log_key(project, seq)?;
        let shared = self.shared.clone();
        blocking(move || {
            shared
                .read(&key)?
                .map(|bytes| numbered_entry(&key, seq, &bytes))
                .transpose()
        })
        .await
    }

    /// One fetch, whatever the number of entries, and none when the copy already has as many as
    /// were asked for.
    async fn entries_since(
        &self,
        project: &ProjectId,
        after: Option<Seq>,
        limit: usize,
    ) -> Result<Vec<Entry>> {
        let first = after.map_or(Some(Seq::FIRST), Seq::next);
        let keys = std::iter::successors(first, |seq| seq.next())
            .take(limit)
            .map(|seq| Ok((seq, log_key(project, seq)?)))
            .collect::<Result<Vec<_>>>()?;
        let shared = self.shared.clone();
        blocking(move || {
            let paths: Vec<String> = keys.iter().map(|(_, key)| key.to_string()).collect();
            let read = |tip: &str| -> Result<Vec<Vec<u8>>> {
                let found = shared.mirror.read_many(tip, &paths)?;
                Ok(found.into_iter().map_while(|bytes| bytes).collect())
            };
            let local = match shared.tip() {
                Some(tip) => read(&tip).unwrap_or_default(),
                None => Vec::new(),
            };
            let found = if local.len() == keys.len() {
                local
            } else {
                read(&shared.refresh()?)?
            };
            keys.iter()
                .zip(found)
                .map(|((seq, key), bytes)| numbered_entry(key, *seq, &bytes))
                .collect()
        })
        .await
    }

    async fn revision(&self, project: &ProjectId, doc: DocId, rev: RevId) -> Result<Option<Bytes>> {
        let key = revision_key(project, doc, rev)?;
        let shared = self.shared.clone();
        blocking(move || shared.read(&key)).await
    }

    async fn checkpoints(&self, project: &ProjectId) -> Result<Vec<Seq>> {
        let prefix = project_key(project, "checkpoints")?;
        let shared = self.shared.clone();
        blocking(move || {
            let mut seqs: Vec<Seq> = shared
                .list(&shared.known()?, &prefix)?
                .iter()
                .filter_map(|key| checkpoint_seq(&prefix, key))
                .collect();
            seqs.sort_unstable();
            Ok(seqs)
        })
        .await
    }

    async fn checkpoint(&self, project: &ProjectId, seq: Seq) -> Result<Option<Bytes>> {
        let key = checkpoint_key(project, seq)?;
        let shared = self.shared.clone();
        blocking(move || shared.read(&key)).await
    }

    async fn put_checkpoint(&self, project: &ProjectId, seq: Seq, bytes: Bytes) -> Result<()> {
        self.writable()?;
        let key = checkpoint_key(project, seq)?;
        let message = format!("{project}: Checkpoint at #{seq}");
        let shared = self.shared.clone();
        blocking(move || {
            shared.change(|tip| {
                let tip = tip.ok_or_else(|| shared.gone())?;
                if shared.mirror.read(tip, key.as_ref())?.is_some() {
                    return Ok(Step::Done(()));
                }
                Ok(Step::Commit {
                    changes: vec![put(&key, &bytes)],
                    message: message.clone(),
                    author: committer(),
                    forget: false,
                    then: (),
                })
            })
        })
        .await
    }

    async fn write_current_view(
        &self,
        project: &ProjectId,
        changes: &[CurrentViewChange],
    ) -> Result<()> {
        self.writable()?;
        let files = view_changes(project, changes)?;
        if files.is_empty() {
            return Ok(());
        }
        let message = format!("{project}: Current View");
        let shared = self.shared.clone();
        blocking(move || {
            shared.change(|tip| {
                tip.ok_or_else(|| shared.gone())?;
                Ok(Step::Commit {
                    changes: files.clone(),
                    message: message.clone(),
                    author: committer(),
                    forget: false,
                    then: (),
                })
            })
        })
        .await
    }

    /// A commit that deletes the file would leave it in the history, so the branch is replaced by
    /// one commit without any. The Change Log is the history that counts, and it is in the files.
    async fn erase_revision(&self, project: &ProjectId, doc: DocId, rev: RevId) -> Result<()> {
        self.writable()?;
        let key = revision_key(project, doc, rev)?;
        let message = format!("{project}: erase a Revision");
        let shared = self.shared.clone();
        blocking(move || {
            shared.change(|tip| {
                let tip = tip.ok_or_else(|| shared.gone())?;
                if !shared.mirror.ever_held(tip, key.as_ref())? {
                    return Ok(Step::Done(()));
                }
                Ok(Step::Commit {
                    changes: vec![delete(&key)],
                    message: message.clone(),
                    author: committer(),
                    forget: true,
                    then: (),
                })
            })?;
            if shared.held().is_some() {
                return Ok(());
            }
            // Also when someone else, or an earlier attempt, rewrote the branch.
            let lock = shared.mirror.lock()?;
            Ok(shared.mirror.forget_unreachable(&lock)?)
        })
        .await
    }

    async fn remove_content(&self, project: &ProjectId) -> Result<RemovedContent> {
        self.writable()?;
        let revisions = project_key(project, "revisions")?;
        let checkpoints = project_key(project, "checkpoints")?;
        let current = project_key(project, "current")?;
        let message = format!("{project}: moved to another Store");
        let shared = self.shared.clone();
        blocking(move || {
            shared.change(|tip| {
                let tip = tip.ok_or_else(|| shared.gone())?;
                let mut removed = RemovedContent::default();
                let mut changes = Vec::new();
                // Only keys of exactly our shape go: a Project whose id nests under this one
                // keeps its objects under the same prefixes.
                for key in shared.list(tip, &revisions)? {
                    if parse_revision_key(&revisions, &key).is_some() {
                        removed.revisions += 1;
                        changes.push(delete(&key));
                    }
                }
                for key in shared.list(tip, &checkpoints)? {
                    if checkpoint_seq(&checkpoints, &key).is_some() {
                        removed.checkpoints += 1;
                        changes.push(delete(&key));
                    }
                }
                for key in shared.list(tip, &current)? {
                    if relative(&current, &key).is_some_and(is_view_path) {
                        removed.views += 1;
                        changes.push(delete(&key));
                    }
                }
                if changes.is_empty() {
                    return Ok(Step::Done(removed));
                }
                Ok(Step::Commit {
                    changes,
                    message: message.clone(),
                    author: committer(),
                    forget: true,
                    then: removed,
                })
            })
        })
        .await
    }

    async fn projects(&self) -> Result<Vec<ProjectId>> {
        let prefix = Key::from("projects");
        let shared = self.shared.clone();
        blocking(move || {
            let found: BTreeSet<ProjectId> = shared
                .list(&shared.refresh()?, &prefix)?
                .iter()
                .filter_map(|key| owning_project(relative(&prefix, key)?))
                .collect();
            Ok(found.into_iter().collect())
        })
        .await
    }

    /// An append commits a Revision along with the entry that names it, so there are none to
    /// find that were never committed. One not in `keep` is an erasure's leftover, or newer than
    /// what `keep` was made from.
    async fn sweep(
        &self,
        project: &ProjectId,
        keep: &HashSet<(DocId, RevId)>,
        grace: Duration,
        dry_run: bool,
    ) -> Result<SweepReport> {
        self.writable()?;
        let revisions = project_key(project, "revisions")?;
        let checkpoints = project_key(project, "checkpoints")?;
        let keep = keep.clone();
        let message = format!("{project}: sweep");
        let shared = self.shared.clone();
        blocking(move || {
            shared.refresh()?;
            shared.change(|tip| {
                let tip = tip.ok_or_else(|| shared.gone())?;
                let mut report = SweepReport::default();
                let mut changes = Vec::new();
                for key in shared.list(tip, &revisions)? {
                    let Some(id) = parse_revision_key(&revisions, &key) else {
                        continue;
                    };
                    if keep.contains(&id) || !made_before(id.1, grace) {
                        continue;
                    }
                    changes.push(delete(&key));
                    report.revisions.push(id);
                }
                report.revisions.sort_unstable();
                let mut kept: Vec<(Seq, Key)> = shared
                    .list(tip, &checkpoints)?
                    .into_iter()
                    .filter_map(|key| Some((checkpoint_seq(&checkpoints, &key)?, key)))
                    .collect();
                kept.sort_unstable();
                let surplus = kept.len().saturating_sub(CHECKPOINTS_KEPT);
                for (seq, key) in kept.drain(..surplus) {
                    changes.push(delete(&key));
                    report.checkpoints.push(seq);
                }
                if dry_run || changes.is_empty() {
                    return Ok(Step::Done(report));
                }
                Ok(Step::Commit {
                    changes,
                    message: message.clone(),
                    author: committer(),
                    forget: !report.revisions.is_empty(),
                    then: report,
                })
            })
        })
        .await
    }
}

/// Git keeps no time for a file, but a Revision's id is made just before it is committed.
fn made_before(rev: RevId, grace: Duration) -> bool {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH + Duration::from_millis(rev.0.timestamp_ms()))
        .is_ok_and(|age| age > grace)
}

fn numbered_entry(key: &Key, seq: Seq, bytes: &[u8]) -> Result<Entry> {
    let entry = decode_entry(key, seq, bytes)?;
    if entry.seq != seq {
        return Err(StoreError::Corrupt {
            key: key.to_string(),
            reason: format!("it says it is entry {}", entry.seq),
        });
    }
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clone_urls_become_store_urls() {
        for (given, branch, url) in [
            (
                "git@github.com:me/memory.git",
                None,
                "git+ssh://git@github.com/me/memory.git",
            ),
            (
                "https://github.com/me/memory",
                Some("notes/main"),
                "git+https://github.com/me/memory#notes/main",
            ),
            ("/srv/memory.git", None, "git+file:///srv/memory.git"),
            (
                "git+ssh://git@host/x.git#a",
                Some("b"),
                "git+ssh://git@host/x.git#b",
            ),
        ] {
            let location = GitLocation::from_clone_url(given, branch).unwrap();
            assert_eq!(location.url(), url);
            assert_eq!(GitLocation::parse(url).unwrap(), location);
        }
    }

    #[test]
    fn urls_with_secrets_or_odd_branches_are_refused() {
        for bad in [
            "git+https://me:OBVIOUSTESTSECRET@github.com/me/x",
            "git+https://OBVIOUSTESTSECRET@github.com/me/x",
            "git+ssh://git:OBVIOUSTESTSECRET@github.com/me/x",
            "git+file://relative",
            "git+ssh://",
            "git+https://github.com/me/x#",
            "git+https://github.com/me/x#a..b",
            "git+https://github.com/me/x#-f",
            "git+http://github.com/me/x",
            "https://github.com/me/x",
        ] {
            let error = GitLocation::parse(bad).unwrap_err().to_string();
            assert!(!error.contains("OBVIOUSTEST"), "{error}");
        }
        assert!(GitLocation::from_clone_url("ext::sh -c id", None).is_err());
        assert!(GitLocation::from_clone_url("relative/path", None).is_err());
    }
}
