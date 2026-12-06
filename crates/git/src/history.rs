//! Questions about past commits.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::run::{self, nul_fields, parse_error, path_from_bytes, repo_path};
use crate::{GitError, Repo};

impl Repo {
    /// Whether `sha` names a commit this repository has.
    pub fn commit_exists(&self, sha: &str) -> Result<bool, GitError> {
        let mut command = self.git();
        command
            .args(["cat-file", "-e", "--end-of-options"])
            .arg(format!("{sha}^{{commit}}"));
        Ok(run::output(&mut command)?.status.success())
    }

    /// Where the file at `rel_path` in `commit` is now, if it is gone and git detects that
    /// it was renamed. Covers committed, staged and plain working-tree renames. Fails if
    /// `commit` is unknown; check [`Repo::commit_exists`] first.
    pub fn renamed_since(
        &self,
        commit: &str,
        rel_path: impl AsRef<Path>,
    ) -> Result<Option<PathBuf>, GitError> {
        let path = repo_path(rel_path.as_ref())?;
        if self.metadata(&path)?.is_some() {
            return Ok(None);
        }
        // `diff` only sees a plain `mv` once the new file is in an index.
        let index = self.index_copy()?;
        self.stage_working_tree(&index, Path::new("."))?;
        let mut command = self.git_with_index(&index);
        command
            .args(["diff", "--cached", "--find-renames", "-z", "--name-status"])
            .args(["--end-of-options", commit, "--"]);
        find_rename(&run::stdout(&mut command)?, &path)
    }

    /// The files that differ between two commits, for the pre-push hook. A rename lists
    /// both paths.
    ///
    /// The all-zero hashes git passes to that hook are understood. For a deleted branch
    /// (`to`) nothing changed. For a new branch (`from`), `to` is compared with its
    /// merge base with the current branch's upstream, else with the default branch of
    /// `origin` (or the first remote); with neither, every file in `to` is listed.
    pub fn changed_files(&self, from: &str, to: &str) -> Result<Vec<PathBuf>, GitError> {
        if is_zero(to) {
            return Ok(Vec::new());
        }
        let base = if is_zero(from) {
            self.new_branch_base(to)?
        } else {
            Some(from.to_owned())
        };
        let (mut command, name): (Command, _) = match base {
            Some(base) => {
                let mut command = self.git();
                command
                    .args(["diff", "--name-only", "--no-renames", "-z"])
                    .arg("--end-of-options")
                    .arg(format!("{base}..{to}"))
                    .arg("--");
                (command, "diff")
            }
            None => {
                let mut command = self.git();
                command.args(["ls-tree", "-r", "-z", "--name-only", "--end-of-options", to]);
                (command, "ls-tree")
            }
        };
        nul_fields(&run::stdout(&mut command)?)
            .map(|path| path_from_bytes(path, name))
            .collect()
    }

    fn new_branch_base(&self, to: &str) -> Result<Option<String>, GitError> {
        let mut candidates = vec!["@{upstream}".to_owned()];
        if let Some(remote) = self.remote_name(None)? {
            candidates.push(format!("refs/remotes/{remote}/HEAD"));
        }
        for candidate in candidates {
            let mut resolve = self.git();
            resolve
                .args(["rev-parse", "--quiet", "--verify"])
                .arg(format!("{candidate}^{{commit}}"));
            let result = run::output(&mut resolve)?;
            // Git reports a missing upstream as a failure, which here just means "none".
            if !result.status.success() {
                continue;
            }
            let other = run::line(&result.stdout, "rev-parse")?;
            let mut merge_base = self.git();
            merge_base.args(["merge-base", "--end-of-options", &other, to]);
            if let Some(base) = run::optional_line(&mut merge_base, "merge-base")? {
                return Ok(Some(base));
            }
        }
        Ok(None)
    }
}

fn is_zero(sha: &str) -> bool {
    !sha.is_empty() && sha.bytes().all(|b| b == b'0')
}

/// Searches `--name-status -z` output for a rename of `from`.
fn find_rename(output: &[u8], from: &Path) -> Result<Option<PathBuf>, GitError> {
    let mut fields = nul_fields(output);
    while let Some(status) = fields.next() {
        let error = || parse_error("diff --name-status", output);
        let first = path_from_bytes(fields.next().ok_or_else(error)?, "diff")?;
        if status.starts_with(b"R") || status.starts_with(b"C") {
            let second = path_from_bytes(fields.next().ok_or_else(error)?, "diff")?;
            if status.starts_with(b"R") && first == from {
                return Ok(Some(second));
            }
        }
    }
    Ok(None)
}
