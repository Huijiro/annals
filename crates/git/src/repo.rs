//! Finding a repository and reading its refs and remotes.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::GitError;
use crate::run::{self, git};

/// Who git records as the author of a commit made here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub name: String,
    pub email: String,
}

/// One worktree of a git repository.
#[derive(Debug, Clone)]
pub struct Repo {
    root: PathBuf,
    git_dir: PathBuf,
    common_dir: PathBuf,
}

impl Repo {
    /// Finds the worktree containing the directory `path`.
    pub fn discover(path: impl AsRef<Path>) -> Result<Repo, GitError> {
        let path = path.as_ref();
        let not_a_repository = || GitError::NotARepository {
            path: path.to_owned(),
        };
        if !path.is_dir() {
            return Err(not_a_repository());
        }
        let mut command = git(path);
        command.args([
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-dir",
            "--git-common-dir",
        ]);
        let result = run::output(&mut command)?;
        if !result.status.success() {
            let stderr = String::from_utf8_lossy(&result.stderr);
            // The second message is git's answer inside a bare repository or a `.git` directory.
            if stderr.contains("not a git repository")
                || stderr.contains("must be run in a work tree")
            {
                return Err(not_a_repository());
            }
            return Err(run::failure(&command, &result));
        }
        let lines = result
            .stdout
            .split(|&b| b == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| run::path_from_bytes(line, "rev-parse"))
            .collect::<Result<Vec<_>, _>>()?;
        match <[PathBuf; 3]>::try_from(lines) {
            Ok([root, git_dir, common_dir]) => Ok(Repo {
                root,
                git_dir,
                common_dir,
            }),
            Err(_) => Err(run::parse_error("rev-parse", &result.stdout)),
        }
    }

    /// The root of this worktree.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The git directory shared by all worktrees, as an absolute path.
    pub fn common_dir(&self) -> &Path {
        &self.common_dir
    }

    /// The git directory of this worktree alone, which holds its index.
    pub(crate) fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    /// The root of the main worktree, the same from every linked worktree.
    pub fn main_worktree_root(&self) -> Result<PathBuf, GitError> {
        if self.git_dir == self.common_dir {
            return Ok(self.root.clone());
        }
        let no_main_worktree = |reason| GitError::NoMainWorktree {
            git_dir: self.common_dir.clone(),
            reason,
        };
        if self.common_config("core.bare")?.as_deref() == Some("true") {
            return Err(no_main_worktree("it is a bare repository"));
        }
        // Submodules keep their git directory away from the worktree and record where it is.
        if let Some(worktree) = self.common_config("core.worktree")? {
            return Ok(Repo::discover(self.common_dir.join(worktree))?.root);
        }
        match self.common_dir.parent() {
            Some(parent) if self.common_dir.file_name() == Some(".git".as_ref()) => {
                Ok(parent.to_owned())
            }
            _ => Err(no_main_worktree(
                "its git directory does not say where the main worktree is",
            )),
        }
    }

    /// Reads a setting of the main worktree, ignoring this worktree's overrides.
    fn common_config(&self, key: &str) -> Result<Option<String>, GitError> {
        // `config.worktree` wins over `config` when `extensions.worktreeConfig` is on.
        for name in ["config.worktree", "config"] {
            let file = self.common_dir.join(name);
            if !file.is_file() {
                continue;
            }
            let mut command = self.git();
            command
                .args(["config", "--file"])
                .arg(file)
                .args(["--get", key]);
            if let Some(value) = run::optional_line(&mut command, "config")? {
                return Ok(Some(value));
            }
        }
        Ok(None)
    }

    /// The commit at HEAD, or `None` on an unborn branch.
    pub fn head(&self) -> Result<Option<String>, GitError> {
        let mut command = self.git();
        command.args(["rev-parse", "--quiet", "--verify", "HEAD^{commit}"]);
        run::optional_line(&mut command, "rev-parse")
    }

    /// The checked-out branch, or `None` when HEAD is detached.
    pub fn current_branch(&self) -> Result<Option<String>, GitError> {
        let mut command = self.git();
        command.args(["symbolic-ref", "--quiet", "HEAD"]);
        let name = run::optional_line(&mut command, "symbolic-ref")?;
        Ok(name.map(|name| match name.strip_prefix("refs/heads/") {
            Some(branch) => branch.to_owned(),
            None => name,
        }))
    }

    /// `user.name` and `user.email` as `git config` resolves them here, or `None` unless both
    /// are set.
    pub fn user_identity(&self) -> Result<Option<Identity>, GitError> {
        let (Some(name), Some(email)) = (self.config("user.name")?, self.config("user.email")?)
        else {
            return Ok(None);
        };
        Ok(Some(Identity { name, email }))
    }

    /// A setting as `git config` resolves it here. An empty value counts as unset, since git
    /// refuses to commit with one.
    pub fn config(&self, key: &str) -> Result<Option<String>, GitError> {
        let mut command = self.git();
        command.args(["config", "--get", key]);
        Ok(run::optional_line(&mut command, "config")?.filter(|value| !value.is_empty()))
    }

    /// The URL of the named remote. With no name, that of `origin`, else of the first remote.
    pub fn remote_url(&self, name: Option<&str>) -> Result<Option<String>, GitError> {
        let Some(remote) = self.remote_name(name)? else {
            return Ok(None);
        };
        let mut command = self.git();
        command.args(["remote", "get-url", "--", &remote]);
        run::line(&run::stdout(&mut command)?, "remote get-url").map(Some)
    }

    pub(crate) fn remote_name(&self, name: Option<&str>) -> Result<Option<String>, GitError> {
        let mut command = self.git();
        command.arg("remote");
        let output = run::stdout(&mut command)?;
        let mut remotes = run::text(&output, "remote")?.lines();
        let found = match name {
            Some(name) => remotes.find(|remote| *remote == name),
            None => remotes
                .clone()
                .find(|remote| *remote == "origin")
                .or_else(|| remotes.next()),
        };
        Ok(found.map(str::to_owned))
    }

    pub(crate) fn git(&self) -> Command {
        git(&self.root)
    }
}
