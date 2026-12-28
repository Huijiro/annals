//! All git access for annals goes through this crate, which runs the user's `git`
//! command rather than a git library (ADR 0002). Needs git 2.31 or later.

mod content;
mod error;
mod files;
mod history;
mod hooks;
mod mirror;
mod remote;
mod repo;
mod run;

pub use content::{StatusEntry, StatusKind};
pub use error::GitError;
pub use files::FileCommit;
pub use hooks::{CommitSummary, Hook, HookInstall, HookManager, HookState};
pub use mirror::{Base, FileChange, Mirror, MirrorLock, PushOutcome};
pub use remote::normalize_remote;
pub use repo::{Identity, Repo};
