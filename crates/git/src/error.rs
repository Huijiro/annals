use std::io;
use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("the `git` command was not found; install git and make sure it is on PATH")]
    GitNotFound,
    #[error("{} is not inside a git worktree", path.display())]
    NotARepository { path: PathBuf },
    #[error("`git {}` failed ({}): {stderr}", args.join(" "), exit_text(*status))]
    CommandFailed {
        args: Vec<String>,
        /// `None` when git was killed by a signal.
        status: Option<i32>,
        stderr: String,
    },
    #[error("unexpected output from `git {command}`: {detail}")]
    Parse {
        command: &'static str,
        detail: String,
    },
    #[error("no main worktree for the repository at {}: {reason}", git_dir.display())]
    NoMainWorktree {
        git_dir: PathBuf,
        reason: &'static str,
    },
    #[error("{} is not a relative path inside the repository", path.display())]
    OutsideRepository { path: PathBuf },
    #[error(
        "git did not finish within {seconds} seconds. It cannot ask for a passphrase or a login \
         here, so check that the remote answers and that your key or credential helper works"
    )]
    TimedOut { seconds: u64 },
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
}

fn exit_text(status: Option<i32>) -> String {
    status.map_or_else(
        || "killed by a signal".to_owned(),
        |code| format!("exit status {code}"),
    )
}
