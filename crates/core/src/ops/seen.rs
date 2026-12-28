//! Which Store this machine last found a Project's memory in, at each place a Store can be.
//! A Store that `git clean -fdx` deleted is otherwise replaced by an empty one without a word
//! (ADR 0004).

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::index::sqlite::cache_root;
use crate::skill;
use crate::store::{ProjectId, StoreId};

/// `<cache>/annals/seen/`. `None` without a home directory, and then nothing is remembered.
pub(super) fn default_seen() -> Option<PathBuf> {
    cache_root(env::var_os("XDG_CACHE_HOME"), env::home_dir())
        .map(|cache| cache.join("annals/seen"))
}

/// The record for one Project at one Store URL: a file holding the Store's id. The URL is
/// part of the key because clones of a repository share a Project id but not a Store.
pub(super) struct Seen {
    path: PathBuf,
    recorded: AtomicBool,
}

impl Seen {
    pub fn new(directory: &Path, project: &ProjectId, url: &str) -> Self {
        Self {
            path: directory.join(skill::hash(&format!("{project}\n{url}"))),
            recorded: AtomicBool::new(false),
        }
    }

    /// The id of the Store last seen here. A record that cannot be read counts as none: it
    /// only serves a warning, so it must not fail a request.
    pub fn last(&self) -> Option<String> {
        let id = fs::read_to_string(&self.path).ok()?;
        let id = id.trim();
        (!id.is_empty()).then(|| id.to_owned())
    }

    /// Call it only once the Store holds something of the Project: an empty newcomer must not
    /// take the place of the Store that was lost, or the warning would come only once.
    pub fn record(&self, store: StoreId) {
        if self.recorded.load(Ordering::Relaxed) {
            return;
        }
        let id = store.to_string();
        if self.last().as_deref() == Some(&id) || self.write(&id).is_ok() {
            self.recorded.store(true, Ordering::Relaxed);
        }
    }

    fn write(&self, id: &str) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&self.path, format!("{id}\n"))
    }
}
