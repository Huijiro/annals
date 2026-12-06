//! What git hooks need (spec §11): the files a push sends, the commit just made, and
//! putting `mcp-docs hook <name>` wherever the repository's hook manager looks for it.

use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use crate::run::{self, parse_error};
use crate::{GitError, Repo};

mod manager;

pub use manager::{HookInstall, HookManager, HookState};

/// The git hooks mcp-docs can be run from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hook {
    PrePush,
    PostCommit,
}

impl Hook {
    pub const ALL: [Self; 2] = [Self::PrePush, Self::PostCommit];

    pub fn name(self) -> &'static str {
        match self {
            Self::PrePush => "pre-push",
            Self::PostCommit => "post-commit",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|hook| hook.name() == name)
    }
}

impl fmt::Display for Hook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitSummary {
    /// The abbreviated hash.
    pub short: String,
    pub subject: String,
    /// Such as "2 files changed, 3 insertions(+)"; empty for a commit that changes nothing.
    pub stat: String,
}

impl Repo {
    /// The files changed by what a push sends, given the lines git writes to the pre-push
    /// hook: `<local ref> <local oid> <remote ref> <remote oid>`.
    pub fn pushed_files(&self, input: &str) -> Result<Vec<PathBuf>, GitError> {
        let mut files = BTreeSet::new();
        for line in input.lines().filter(|line| !line.trim().is_empty()) {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let [_, local, _, remote] = fields[..] else {
                return Err(parse_error("pre-push input", line.as_bytes()));
            };
            // A commit the remote has and this clone does not, as before a forced push,
            // leaves nothing to compare with, so the push counts as a new branch.
            let unknown = !is_zero(remote) && !self.commit_exists(remote)?;
            let from = if unknown {
                "0".repeat(remote.len())
            } else {
                remote.to_owned()
            };
            files.extend(self.changed_files(&from, local)?);
        }
        Ok(files.into_iter().collect())
    }

    pub fn commit_summary(&self, commit: &str) -> Result<CommitSummary, GitError> {
        let mut command = self.git();
        command
            .args(["show", "--no-patch", "--no-show-signature"])
            .args(["--format=%h%x00%s", "--end-of-options", commit, "--"]);
        let output = run::stdout(&mut command)?;
        let line = run::line(&output, "show")?;
        let (short, subject) = line
            .split_once('\0')
            .ok_or_else(|| parse_error("show", &output))?;
        let mut command = self.git();
        command
            .args(["show", "--format=", "--shortstat", "--no-show-signature"])
            .args([
                "--diff-merges=first-parent",
                "--end-of-options",
                commit,
                "--",
            ]);
        let stat = run::stdout(&mut command)?;
        Ok(CommitSummary {
            short: short.to_owned(),
            subject: subject.to_owned(),
            stat: run::text(&stat, "show")?.trim().to_owned(),
        })
    }

    /// Whether git leaves the untracked file at `path` out of commits.
    pub fn is_ignored(&self, path: &Path) -> Result<bool, GitError> {
        let mut command = std::process::Command::new("git");
        // `check-ignore` refuses `--literal-pathspecs`, which every other command is given.
        command
            .arg("-C")
            .arg(self.root())
            .args(["check-ignore", "--quiet", "--"])
            .arg(path)
            .env("LC_ALL", "C");
        run::clear_overrides(&mut command);
        let result = run::output(&mut command)?;
        match result.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(run::failure(&command, &result)),
        }
    }
}

fn is_zero(oid: &str) -> bool {
    !oid.is_empty() && oid.bytes().all(|byte| byte == b'0')
}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> GitError {
    let path = path.to_owned();
    move |source| GitError::Io { path, source }
}
