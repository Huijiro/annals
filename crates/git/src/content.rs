//! What is in the working tree: hashes for Pins, and the batch reads behind Staleness.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::run::{self, nul_fields, parse_error, path_from_bytes, repo_path};
use crate::{GitError, Repo};

/// A path that differs between HEAD, the index and the working tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusEntry {
    /// Relative to the worktree root.
    pub path: PathBuf,
    pub kind: StatusKind,
}

/// The net change from HEAD to the working tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusKind {
    /// Includes type changes and unresolved merge conflicts.
    Modified,
    Added,
    Deleted,
    Renamed {
        from: PathBuf,
    },
    /// A file removed from the index but kept on disk is reported as both `Deleted` and
    /// `Untracked`.
    Untracked,
}

impl Repo {
    /// The git blob hash of a working-tree file, after the repository's filters. `None`
    /// when there is no file at the path. A symlink hashes as its target, as git stores it.
    pub fn hash_object(&self, rel_path: impl AsRef<Path>) -> Result<Option<String>, GitError> {
        let path = repo_path(rel_path.as_ref())?;
        let Some(metadata) = self.metadata(&path)? else {
            return Ok(None);
        };
        let mut command = self.git();
        command.arg("hash-object");
        let _scratch;
        if metadata.is_symlink() {
            // `git hash-object` follows links, which would not match the index.
            let scratch = self.scratch("link")?;
            write_link_target(&self.root().join(&path), &scratch.0)?;
            command.args(["--no-filters", "--"]).arg(&scratch.0);
            _scratch = scratch;
        } else if metadata.is_file() {
            command.arg("--").arg(&path);
        } else {
            return Ok(None);
        }
        run::line(&run::stdout(&mut command)?, "hash-object").map(Some)
    }

    /// The git tree hash of a working-tree directory, including untracked files that are
    /// not ignored. `None` when there is no directory at the path, or git would track
    /// nothing in it. The user's index is not touched, but git does write the hashed
    /// objects into the object database.
    pub fn hash_tree(&self, rel_dir: impl AsRef<Path>) -> Result<Option<String>, GitError> {
        let dir = repo_path(rel_dir.as_ref())?;
        if !self.metadata(&dir)?.is_some_and(|m| m.is_dir()) {
            return Ok(None);
        }
        let pathspec = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            &dir
        };
        let index = self.index_copy()?;
        self.stage_working_tree(&index, pathspec)?;
        self.drop_conflicts(&index)?;

        let mut list = self.git_with_index(&index);
        list.args(["ls-files", "-z", "--"]).arg(pathspec);
        if run::stdout(&mut list)?.is_empty() {
            return Ok(None);
        }

        let mut write = self.git_with_index(&index);
        write.args(["write-tree", "--missing-ok"]);
        if !dir.as_os_str().is_empty() {
            let mut prefix = std::ffi::OsString::from("--prefix=");
            prefix.push(&dir);
            prefix.push("/");
            write.arg(prefix);
        }
        run::line(&run::stdout(&mut write)?, "write-tree").map(Some)
    }

    /// Whether the path differs from HEAD, in the index or the working tree. Ignored
    /// files do not count.
    pub fn is_dirty(&self, rel_path: impl AsRef<Path>) -> Result<bool, GitError> {
        let path = repo_path(rel_path.as_ref())?;
        let mut command = self.status_command();
        if !path.as_os_str().is_empty() {
            command.arg("--").arg(path);
        }
        Ok(!run::stdout(&mut command)?.is_empty())
    }

    /// The blob hash of every file in the index. Conflicted files and submodules are left
    /// out; [`Repo::status`] reports them when they differ from HEAD.
    pub fn ls_files_stage(&self) -> Result<HashMap<PathBuf, String>, GitError> {
        let mut command = self.git();
        command.args(["ls-files", "-s", "-z"]);
        parse_stage(&run::stdout(&mut command)?)
    }

    pub fn status(&self) -> Result<Vec<StatusEntry>, GitError> {
        parse_status(&run::stdout(&mut self.status_command())?)
    }

    fn status_command(&self) -> Command {
        let mut command = self.git();
        command.args([
            "status",
            "--porcelain=v2",
            "-z",
            "--untracked-files=all",
            "--renames",
        ]);
        command
    }

    /// `None` when nothing is at the path.
    pub(crate) fn metadata(&self, path: &Path) -> Result<Option<fs::Metadata>, GitError> {
        let full = self.root().join(path);
        match fs::symlink_metadata(&full) {
            Ok(metadata) => Ok(Some(metadata)),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                Ok(None)
            }
            Err(source) => Err(GitError::Io { path: full, source }),
        }
    }

    /// A throwaway copy of the index, so the working tree can be staged without touching
    /// the user's. Starting from the real one keeps force-added ignored files and spares
    /// rehashing unchanged ones.
    pub(crate) fn index_copy(&self) -> Result<Scratch, GitError> {
        let real = self.git_dir().join("index");
        let copy = self.scratch("index")?;
        let io_error = |source| GitError::Io {
            path: copy.0.clone(),
            source,
        };
        match fs::copy(&real, &copy.0) {
            Ok(_) => {
                // Git spots files edited in the same instant as the index was written by
                // comparing timestamps, so the copy must keep the original's.
                let modified = fs::metadata(&real)
                    .and_then(|m| m.modified())
                    .map_err(io_error)?;
                File::options()
                    .write(true)
                    .open(&copy.0)
                    .and_then(|file| file.set_modified(modified))
                    .map_err(io_error)?;
            }
            // A new repository has no index yet; git creates the copy itself.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(source) => return Err(io_error(source)),
        }
        Ok(copy)
    }

    pub(crate) fn git_with_index(&self, index: &Scratch) -> Command {
        let mut command = self.git();
        command.env("GIT_INDEX_FILE", &index.0);
        command
    }

    pub(crate) fn stage_working_tree(
        &self,
        index: &Scratch,
        pathspec: &Path,
    ) -> Result<(), GitError> {
        let mut command = self.git_with_index(index);
        command.args(["add", "-A", "--"]).arg(pathspec);
        let result = run::output(&mut command)?;
        // Naming an ignored directory makes `add` complain, after it has staged the
        // tracked files inside, which is all there is to stage there.
        let only_ignored = result.status.code() == Some(1)
            && String::from_utf8_lossy(&result.stderr)
                .contains("ignored by one of your .gitignore");
        if result.status.success() || only_ignored {
            Ok(())
        } else {
            Err(run::failure(&command, &result))
        }
    }

    /// `write-tree` refuses an index with conflicts anywhere, even outside the directory
    /// being hashed. Conflicts inside it were resolved by staging the working tree.
    fn drop_conflicts(&self, index: &Scratch) -> Result<(), GitError> {
        let mut list = self.git_with_index(index);
        list.args(["ls-files", "-u", "-z"]);
        let output = run::stdout(&mut list)?;
        let mut paths = nul_fields(&output)
            .map(|record| stage_record(record).map(|entry| entry.path))
            .collect::<Result<Vec<_>, _>>()?;
        paths.dedup();
        if paths.is_empty() {
            return Ok(());
        }
        let mut remove = self.git_with_index(index);
        remove.args(["update-index", "--force-remove", "--"]);
        for path in paths {
            remove.arg(path_from_bytes(path, "ls-files")?);
        }
        run::stdout(&mut remove).map(drop)
    }

    /// A unique file name in this worktree's git directory.
    fn scratch(&self, purpose: &str) -> Result<Scratch, GitError> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let name = format!(
            "mcp-docs-{purpose}.{}.{nanos}.{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        Ok(Scratch(self.git_dir().join(name)))
    }
}

/// A temporary file, removed on drop.
pub(crate) struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        // Drop cannot report failure, and a leftover scratch file is harmless.
        let _ = fs::remove_file(&self.0);
    }
}

fn write_link_target(link: &Path, destination: &Path) -> Result<(), GitError> {
    let target = fs::read_link(link).map_err(|source| GitError::Io {
        path: link.to_owned(),
        source,
    })?;
    fs::write(destination, target.as_os_str().as_encoded_bytes()).map_err(|source| GitError::Io {
        path: destination.to_owned(),
        source,
    })
}

/// One record of `ls-files -s -z` or `ls-files -u -z`.
struct StageRecord<'a> {
    mode: &'a [u8],
    hash: &'a [u8],
    stage: &'a [u8],
    path: &'a [u8],
}

/// Splits `<mode> <hash> <stage>\t<path>`.
fn stage_record(record: &[u8]) -> Result<StageRecord<'_>, GitError> {
    let error = || parse_error("ls-files", record);
    let tab = record.iter().position(|&b| b == b'\t').ok_or_else(error)?;
    let (info, path) = (&record[..tab], &record[tab + 1..]);
    let mut parts = info.split(|&b| b == b' ');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(mode), Some(hash), Some(stage), None) => Ok(StageRecord {
            mode,
            hash,
            stage,
            path,
        }),
        _ => Err(error()),
    }
}

fn parse_stage(output: &[u8]) -> Result<HashMap<PathBuf, String>, GitError> {
    const SUBMODULE: &[u8] = b"160000";
    let mut files = HashMap::new();
    for record in nul_fields(output) {
        let StageRecord {
            mode,
            hash,
            stage,
            path,
        } = stage_record(record)?;
        if stage == b"0" && mode != SUBMODULE {
            files.insert(
                path_from_bytes(path, "ls-files")?,
                run::text(hash, "ls-files")?.to_owned(),
            );
        }
    }
    Ok(files)
}

fn parse_status(output: &[u8]) -> Result<Vec<StatusEntry>, GitError> {
    let mut entries = Vec::new();
    let mut records = nul_fields(output);
    while let Some(record) = records.next() {
        let error = || parse_error("status", record);
        // The path is the last of a fixed number of space-separated fields, and may
        // itself contain spaces.
        let field_count = match record.first() {
            Some(b'1') => 9,
            Some(b'2') => 10,
            Some(b'u') => 11,
            Some(b'?') => 2,
            Some(b'!' | b'#') => continue,
            _ => return Err(error()),
        };
        let fields: Vec<&[u8]> = record.splitn(field_count, |&b| b == b' ').collect();
        if fields.len() != field_count {
            return Err(error());
        }
        let mut path = path_from_bytes(fields[field_count - 1], "status")?;
        let kind = match (fields[0], fields[1]) {
            (b"?", _) => StatusKind::Untracked,
            (b"u", b"DD") => StatusKind::Deleted,
            (b"u", _) => StatusKind::Modified,
            (b"1", &[staged, unstaged]) => match (staged, unstaged) {
                (_, b'D') | (b'D', _) => StatusKind::Deleted,
                (b'A', _) | (_, b'A') => StatusKind::Added,
                _ => StatusKind::Modified,
            },
            (b"2", &[_, unstaged]) => {
                let from = path_from_bytes(records.next().ok_or_else(error)?, "status")?;
                let renamed = fields[8].starts_with(b"R");
                match (renamed, unstaged) {
                    // Renamed and then deleted: what HEAD knows is the original.
                    (true, b'D') => {
                        path = from;
                        StatusKind::Deleted
                    }
                    (false, b'D') => StatusKind::Deleted,
                    (true, _) => StatusKind::Renamed { from },
                    (false, _) => StatusKind::Added,
                }
            }
            _ => return Err(error()),
        };
        entries.push(StatusEntry { path, kind });
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_output_is_an_error() {
        for output in [
            &b"x nonsense\0"[..],
            b"1 .M N... path\0",
            b"2 R. N... 100644 100644 100644 aaa bbb R100 new\0",
        ] {
            assert!(matches!(parse_status(output), Err(GitError::Parse { .. })));
        }
        assert!(matches!(
            parse_stage(b"100644 abc path\0"),
            Err(GitError::Parse { .. })
        ));
    }

    #[test]
    fn conflicts_and_copies_have_a_net_kind() {
        let output = b"u UU N... 100644 100644 100644 100644 a b c both\0\
            u DD N... 100644 000000 000000 000000 a b c gone\0\
            2 C. N... 100644 100644 100644 a a C100 copy\0original\0\
            2 RD N... 100644 100644 000000 a a R100 new\0old\0";
        let entries = parse_status(output).unwrap();
        let summary: Vec<_> = entries
            .iter()
            .map(|e| (e.path.to_str().unwrap(), e.kind.clone()))
            .collect();
        assert_eq!(
            summary,
            [
                ("both", StatusKind::Modified),
                ("gone", StatusKind::Deleted),
                ("copy", StatusKind::Added),
                ("old", StatusKind::Deleted),
            ]
        );
    }
}
