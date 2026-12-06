//! The working tree's files, and what git knows of each: for `import`.

use std::path::{Path, PathBuf};

use crate::run::{self, nul_fields, parse_error, path_from_bytes, repo_path};
use crate::{GitError, Identity, Repo};

/// The last commit that touched a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileCommit {
    pub sha: String,
    pub author: Identity,
    /// The author date, in seconds since the Unix epoch.
    pub at: i64,
}

impl Repo {
    /// `None` for a path that no commit has touched.
    pub fn last_commit(&self, rel_path: impl AsRef<Path>) -> Result<Option<FileCommit>, GitError> {
        let path = repo_path(rel_path.as_ref())?;
        if self.head()?.is_none() {
            return Ok(None);
        }
        let mut command = self.git();
        command
            .args(["log", "-1", "--no-show-signature"])
            .arg("--format=%H%x00%an%x00%ae%x00%at")
            .arg("--")
            .arg(path);
        let output = run::stdout(&mut command)?;
        if output.is_empty() {
            return Ok(None);
        }
        let error = || parse_error("log", &output);
        let mut fields = run::text(&output, "log")?.trim_end().split('\0');
        match (fields.next(), fields.next(), fields.next(), fields.next()) {
            (Some(sha), Some(name), Some(email), Some(at)) => Ok(Some(FileCommit {
                sha: sha.to_owned(),
                author: Identity {
                    name: name.to_owned(),
                    email: email.to_owned(),
                },
                at: at.parse().map_err(|_| error())?,
            })),
            _ => Err(error()),
        }
    }

    /// The files under a directory that are tracked, or untracked and not ignored, relative to
    /// the worktree root and in order. Tracked files that are gone from disk are included.
    pub fn list_files(&self, rel_dir: impl AsRef<Path>) -> Result<Vec<PathBuf>, GitError> {
        let dir = repo_path(rel_dir.as_ref())?;
        let mut command = self.git();
        command.args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ]);
        if !dir.as_os_str().is_empty() {
            command.arg("--").arg(dir);
        }
        let mut files = nul_fields(&run::stdout(&mut command)?)
            .map(|path| path_from_bytes(path, "ls-files"))
            .collect::<Result<Vec<_>, _>>()?;
        files.sort();
        files.dedup();
        Ok(files)
    }

    /// Deletes a file from the working tree, staging the deletion if git tracks it. Nothing
    /// is committed, and local changes to the file do not stop it.
    pub fn delete_file(&self, rel_path: impl AsRef<Path>) -> Result<(), GitError> {
        let path = repo_path(rel_path.as_ref())?;
        let mut tracked = self.git();
        tracked.args(["ls-files", "-z", "--"]).arg(&path);
        if run::stdout(&mut tracked)?.is_empty() {
            let full = self.root().join(&path);
            return std::fs::remove_file(&full)
                .map_err(|source| GitError::Io { path: full, source });
        }
        let mut remove = self.git();
        remove.args(["rm", "--quiet", "--force", "--"]).arg(path);
        run::stdout(&mut remove).map(drop)
    }
}
