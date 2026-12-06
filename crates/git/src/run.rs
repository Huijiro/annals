//! How `git` is invoked, and how its output is read.

use std::ffi::OsString;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};

use crate::GitError;

/// Variables that would make git ignore `-C <dir>` or reinterpret our pathspecs. Git sets
/// several of them for hooks.
const INHERITED_OVERRIDES: [&str; 7] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_GLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
];

pub(crate) fn git(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        // File names such as `[id].tsx` are paths, never globs.
        .arg("--literal-pathspecs")
        .stdin(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .env("GIT_OPTIONAL_LOCKS", "0");
    clear_overrides(&mut command);
    command
}

pub(crate) fn clear_overrides(command: &mut Command) {
    for name in INHERITED_OVERRIDES {
        command.env_remove(name);
    }
}

/// Runs git, leaving the exit status for the caller to judge.
pub(crate) fn output(command: &mut Command) -> Result<Output, GitError> {
    command.output().map_err(|source| match source.kind() {
        io::ErrorKind::NotFound => GitError::GitNotFound,
        _ => GitError::Io {
            path: PathBuf::from("git"),
            source,
        },
    })
}

pub(crate) fn failure(command: &Command, output: &Output) -> GitError {
    GitError::CommandFailed {
        args: command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect(),
        status: output.status.code(),
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    }
}

pub(crate) fn stdout(command: &mut Command) -> Result<Vec<u8>, GitError> {
    let result = output(command)?;
    if result.status.success() {
        Ok(result.stdout)
    } else {
        Err(failure(command, &result))
    }
}

/// For commands run with `--quiet`, where exit status 1 means "there is no such thing".
pub(crate) fn optional_line(
    command: &mut Command,
    name: &'static str,
) -> Result<Option<String>, GitError> {
    let result = output(command)?;
    match result.status.code() {
        Some(0) => line(&result.stdout, name).map(Some),
        Some(1) => Ok(None),
        _ => Err(failure(command, &result)),
    }
}

/// A single line of UTF-8 output, without its line ending.
pub(crate) fn line(bytes: &[u8], command: &'static str) -> Result<String, GitError> {
    let text = text(bytes, command)?;
    Ok(text.trim_end_matches(['\r', '\n']).to_owned())
}

pub(crate) fn text<'a>(bytes: &'a [u8], command: &'static str) -> Result<&'a str, GitError> {
    std::str::from_utf8(bytes).map_err(|_| parse_error(command, bytes))
}

pub(crate) fn parse_error(command: &'static str, bytes: &[u8]) -> GitError {
    GitError::Parse {
        command,
        detail: String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// The fields of `-z` output.
pub(crate) fn nul_fields(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes.split(|&b| b == 0).filter(|field| !field.is_empty())
}

#[cfg(unix)]
pub(crate) fn path_from_bytes(bytes: &[u8], _command: &'static str) -> Result<PathBuf, GitError> {
    use std::os::unix::ffi::OsStrExt;
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
}

#[cfg(not(unix))]
pub(crate) fn path_from_bytes(bytes: &[u8], command: &'static str) -> Result<PathBuf, GitError> {
    text(bytes, command).map(PathBuf::from)
}

/// Normalises a path relative to the worktree root into the `a/b` form git prints. The
/// root itself becomes the empty path. Paths come from Document bodies, so anything that
/// could leave the repository is rejected.
pub(crate) fn repo_path(path: &Path) -> Result<PathBuf, GitError> {
    let mut joined = OsString::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => {
                if !joined.is_empty() {
                    joined.push("/");
                }
                joined.push(part);
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(GitError::OutsideRepository {
                    path: path.to_owned(),
                });
            }
        }
    }
    Ok(PathBuf::from(joined))
}
