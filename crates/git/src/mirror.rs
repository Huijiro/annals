//! A bare local copy of one branch of a remote repository, and committing to that branch
//! without a worktree. It is what a git-repo Store Backend is made of.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::GitError;
use crate::run::{self, git};

/// The branch as this copy last saw it.
const TIP: &str = "refs/annals/tip";
/// Where a commit is built before it is pushed.
const PENDING: &str = "refs/annals/pending";
/// How long a fetch or push may take. Nothing here can prompt, so longer means a hang.
const NETWORK_TIMEOUT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(5);

/// One file of a commit that differs from the commit before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileChange {
    Put {
        path: String,
        bytes: Vec<u8>,
    },
    /// Removing a file that is not there changes nothing.
    Delete {
        path: String,
    },
}

/// What a commit follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Base<'a> {
    /// The first commit of the branch.
    Nothing,
    Commit(&'a str),
    /// The files of this commit without its history, so that the branch forgets both.
    FilesOf(&'a str),
    /// The files of the first commit, on top of the second: everything between them as one.
    FilesOnto(&'a str, &'a str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    Accepted,
    /// Someone else has moved the branch since this copy last saw it.
    Behind,
}

#[derive(Debug, Clone)]
pub struct Mirror {
    directory: PathBuf,
    url: String,
    branch: String,
}

/// Held while the copy is fetched into, committed to or pushed from, by one process at a time.
#[derive(Debug)]
pub struct MirrorLock {
    _file: File,
}

impl Mirror {
    /// Opens the copy kept in `directory`, creating it if needed. Contacts nothing.
    pub fn open(
        directory: impl Into<PathBuf>,
        url: impl Into<String>,
        branch: impl Into<String>,
    ) -> Result<Self, GitError> {
        let mirror = Self {
            directory: directory.into(),
            url: url.into(),
            branch: branch.into(),
        };
        let io = |source| GitError::Io {
            path: mirror.directory.clone(),
            source,
        };
        fs::create_dir_all(&mirror.directory).map_err(io)?;
        let _lock = mirror.lock()?;
        if !mirror.directory.join("HEAD").is_file() {
            let mut init = git(&mirror.directory);
            // The user's template may bring hooks, which have no business here.
            init.args(["init", "--quiet", "--bare", "--template=", "."]);
            run::stdout(&mut init)?;
        }
        Ok(mirror)
    }

    pub fn branch(&self) -> &str {
        &self.branch
    }

    /// Waits for other processes to be done with this copy.
    pub fn lock(&self) -> Result<MirrorLock, GitError> {
        let path = self.directory.join("annals.lock");
        let failed = |source| GitError::Io {
            path: path.clone(),
            source,
        };
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(failed)?;
        file.lock().map_err(failed)?;
        Ok(MirrorLock { _file: file })
    }

    /// The branch as the last fetch or push left it.
    pub fn tip(&self) -> Result<Option<String>, GitError> {
        self.resolve(TIP)
    }

    /// Asks the remote for the branch, which is `None` when it has no such branch.
    pub fn fetch(&self, lock: &MirrorLock) -> Result<Option<String>, GitError> {
        let mut fetch = self.git();
        fetch
            .args(["fetch", "--quiet", "--no-tags", "--no-write-fetch-head"])
            .arg(&self.url)
            // `+`, because an erasure replaces the branch rather than adding to it.
            .arg(format!("+{}:{TIP}", self.remote_ref()));
        let before = self.tip()?;
        let result = self.network(&mut fetch)?;
        if result.status.success() {
            let now = self.tip()?;
            if let (Some(before), Some(now)) = (&before, &now)
                && before != now
                && !self.leads_to(now, before)?
            {
                // An erasure elsewhere, whose content must not live on in this copy.
                self.forget_unreachable(lock)?;
            }
            return Ok(now);
        }
        let failure = run::failure(&fetch, &result);
        let gone = matches!(&failure, GitError::CommandFailed { stderr, .. }
            if stderr.contains("couldn't find remote ref"));
        if !gone {
            return Err(failure);
        }
        self.set_tip(None)?;
        Ok(None)
    }

    /// Whether `earlier` is part of the history of `commit`.
    fn leads_to(&self, commit: &str, earlier: &str) -> Result<bool, GitError> {
        let mut command = self.git();
        command.args(["rev-list", "--max-count=1", earlier, "--not", commit]);
        Ok(run::stdout(&mut command)?.is_empty())
    }

    /// Whether the remote would take a push from this user, as far as it says without one.
    pub fn check_push(&self, commit: &str) -> Result<(), GitError> {
        let mut push = self.git();
        push.args(["push", "--dry-run", "--quiet", "--no-verify"])
            .arg(&self.url)
            .arg(format!("{commit}:{}", self.remote_ref()));
        let result = self.network(&mut push)?;
        if result.status.success() {
            Ok(())
        } else {
            Err(run::failure(&push, &result))
        }
    }

    /// The file at `path` in `commit`.
    pub fn read(&self, commit: &str, path: &str) -> Result<Option<Vec<u8>>, GitError> {
        Ok(self.read_many(commit, &[path.to_owned()])?.pop().flatten())
    }

    /// The files at `paths` in `commit`, in the same order.
    pub fn read_many(
        &self,
        commit: &str,
        paths: &[String],
    ) -> Result<Vec<Option<Vec<u8>>>, GitError> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let mut input = String::new();
        for path in paths {
            if path.contains('\n') {
                return Err(GitError::OutsideRepository { path: path.into() });
            }
            input.push_str(&format!("{commit}:{path}\n"));
        }
        let mut command = self.git();
        command.args(["cat-file", "--batch"]);
        let output = piped(&mut command, input.into_bytes(), None)?;
        if !output.status.success() {
            return Err(run::failure(&command, &output));
        }
        let mut rest = output.stdout.as_slice();
        paths.iter().map(|_| batched(&mut rest)).collect()
    }

    /// Every file under `prefix` in `commit`, by its full path.
    pub fn list(&self, commit: &str, prefix: &str) -> Result<Vec<String>, GitError> {
        let mut command = self.git();
        command
            .args(["ls-tree", "-r", "-z", "--name-only", commit, "--"])
            .arg(format!("{}/", prefix.trim_end_matches('/')));
        self.names(&mut command)
    }

    /// What is at the root of `commit`.
    pub fn top_level(&self, commit: &str) -> Result<Vec<String>, GitError> {
        let mut command = self.git();
        command.args(["ls-tree", "-z", "--name-only", commit]);
        self.names(&mut command)
    }

    /// Whether `commit` or anything before it touched the file.
    pub fn ever_held(&self, commit: &str, path: &str) -> Result<bool, GitError> {
        let mut command = self.git();
        command.args(["rev-list", "--max-count=1", commit, "--", path]);
        Ok(!run::stdout(&mut command)?.is_empty())
    }

    /// Builds a commit, which nobody sees until it is pushed. `None` when it would hold the
    /// same files as its parent.
    pub fn commit(
        &self,
        _lock: &MirrorLock,
        base: Base<'_>,
        changes: &[FileChange],
        author: (&str, &str),
        message: &str,
    ) -> Result<Option<String>, GitError> {
        let stream = self.stream(base, changes, author, message)?;
        let mut import = self.git();
        import.args(["fast-import", "--quiet", "--force", "--date-format=now"]);
        let output = piped(&mut import, stream, None)?;
        if !output.status.success() {
            return Err(run::failure(&import, &output));
        }
        if let Base::Commit(parent) = base
            && self.resolve(&format!("{PENDING}^{{tree}}"))?
                == self.resolve(&format!("{parent}^{{tree}}"))?
        {
            return Ok(None);
        }
        self.resolve(PENDING)?.map(Some).ok_or(GitError::Parse {
            command: "fast-import",
            detail: "it made no commit".to_owned(),
        })
    }

    /// Moves the remote's branch from `expected` to `commit`, unless it is no longer there.
    pub fn push(
        &self,
        _lock: &MirrorLock,
        commit: &str,
        expected: Option<&str>,
    ) -> Result<PushOutcome, GitError> {
        let target = self.remote_ref();
        let mut push = self.git();
        push.args(["push", "--porcelain", "--no-verify"])
            // An empty expectation says that there must be no such branch.
            .arg(format!(
                "--force-with-lease={target}:{}",
                expected.unwrap_or_default()
            ))
            .arg(&self.url)
            .arg(format!("{commit}:{target}"));
        let result = self.network(&mut push)?;
        if result.status.success() {
            self.set_tip(Some(commit))?;
            return Ok(PushOutcome::Accepted);
        }
        if lost_the_race(&String::from_utf8_lossy(&result.stdout)) {
            return Ok(PushOutcome::Behind);
        }
        let mut failure = run::failure(&push, &result);
        // Why the remote said no is in the report, and only sometimes in stderr too.
        if let GitError::CommandFailed { stderr, .. } = &mut failure
            && let Some(line) = rejection(&String::from_utf8_lossy(&result.stdout))
        {
            stderr.push_str(&format!("\n{line}"));
        }
        Err(failure)
    }

    /// Deletes what the branch no longer leads to from this copy.
    pub fn forget_unreachable(&self, _lock: &MirrorLock) -> Result<(), GitError> {
        let mut drop_pending = self.git();
        drop_pending.args(["update-ref", "-d", PENDING]);
        run::stdout(&mut drop_pending)?;
        let mut collect = self.git();
        collect.args(["gc", "--quiet", "--prune=now"]);
        run::stdout(&mut collect).map(drop)
    }

    fn git(&self) -> Command {
        let mut command = git(&self.directory);
        command
            // Found even where `safe.bareRepository` is `explicit`.
            .arg("--git-dir=.")
            // The user's own hooks are for the user's own repositories.
            .args(["-c", "core.hooksPath=/dev/null"])
            // `gh`, or a token in GH_TOKEN, when no helper of the user's own answers. An added
            // helper is asked last.
            .args([
                "-c",
                "credential.https://github.com.helper=!gh auth git-credential",
            ])
            .env("GIT_ASKPASS", "")
            .env("SSH_ASKPASS_REQUIRE", "never")
            .env("GCM_INTERACTIVE", "never");
        command
    }

    /// Runs a command that talks to the remote, and gives up on one that hangs.
    fn network(&self, command: &mut Command) -> Result<Output, GitError> {
        let mut configured = self.git();
        configured.args(["config", "core.sshCommand"]);
        let ssh_chosen = ["GIT_SSH_COMMAND", "GIT_SSH"]
            .iter()
            .any(|name| std::env::var_os(name).is_some())
            || run::optional_line(&mut configured, "config")?.is_some();
        if !ssh_chosen {
            // A question about a host key or a passphrase would never be answered.
            command.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
        }
        #[cfg(unix)]
        {
            // Its own group, so that giving up also stops the ssh it started.
            std::os::unix::process::CommandExt::process_group(command, 0);
        }
        piped(command, Vec::new(), Some(NETWORK_TIMEOUT))
    }

    fn remote_ref(&self) -> String {
        format!("refs/heads/{}", self.branch)
    }

    fn resolve(&self, name: &str) -> Result<Option<String>, GitError> {
        let mut command = self.git();
        command.args(["rev-parse", "--verify", "--quiet", name]);
        run::optional_line(&mut command, "rev-parse")
    }

    fn set_tip(&self, commit: Option<&str>) -> Result<(), GitError> {
        let mut command = self.git();
        match commit {
            Some(commit) => command.args(["update-ref", TIP, commit]),
            None => command.args(["update-ref", "-d", TIP]),
        };
        run::stdout(&mut command).map(drop)
    }

    fn names(&self, command: &mut Command) -> Result<Vec<String>, GitError> {
        let listed = run::stdout(command)?;
        run::nul_fields(&listed)
            .map(|name| run::text(name, "ls-tree").map(str::to_owned))
            .collect()
    }

    /// The commit as `git fast-import` reads it: one process, whatever the number of files.
    fn stream(
        &self,
        base: Base<'_>,
        changes: &[FileChange],
        (name, email): (&str, &str),
        message: &str,
    ) -> Result<Vec<u8>, GitError> {
        let mut stream = format!(
            "commit {PENDING}\ncommitter {} <{}> now\ndata {}\n{message}\n",
            identity(name),
            identity(email),
            message.len()
        )
        .into_bytes();
        match base {
            Base::Nothing => {}
            Base::Commit(parent) => stream.extend(format!("from {parent}\n").bytes()),
            Base::FilesOf(commit) | Base::FilesOnto(commit, _) => {
                if let Base::FilesOnto(_, parent) = base {
                    stream.extend(format!("from {parent}\n").bytes());
                }
                let tree = self
                    .resolve(&format!("{commit}^{{tree}}"))?
                    .ok_or_else(|| GitError::Parse {
                        command: "rev-parse",
                        detail: format!("{commit} is gone"),
                    })?;
                stream.extend(format!("M 040000 {tree} \"\"\n").bytes());
            }
        }
        for change in changes {
            match change {
                FileChange::Put { path, bytes } => {
                    stream.extend(
                        format!("M 100644 inline {}\ndata {}\n", quoted(path)?, bytes.len())
                            .bytes(),
                    );
                    stream.extend(bytes);
                    stream.push(b'\n');
                }
                FileChange::Delete { path } => {
                    stream.extend(format!("D {}\n", quoted(path)?).bytes());
                }
            }
        }
        stream.extend(b"\ndone\n");
        Ok(stream)
    }
}

/// A path as `git fast-import` reads it.
fn quoted(path: &str) -> Result<String, GitError> {
    if path.is_empty() || path.contains(char::is_control) {
        return Err(GitError::OutsideRepository { path: path.into() });
    }
    Ok(format!(
        "\"{}\"",
        path.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

fn identity(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() && !matches!(c, '<' | '>'))
        .collect()
}

/// Takes the next answer of `git cat-file --batch` off the front of `rest`.
fn batched(rest: &mut &[u8]) -> Result<Option<Vec<u8>>, GitError> {
    let bad = |bytes: &[u8]| run::parse_error("cat-file --batch", bytes);
    let end = rest
        .iter()
        .position(|&byte| byte == b'\n')
        .ok_or_else(|| bad(rest))?;
    let (header, after) = (&rest[..end], &rest[end + 1..]);
    let text = run::text(header, "cat-file --batch")?;
    if text.ends_with(" missing") {
        *rest = after;
        return Ok(None);
    }
    let mut fields = text.rsplit(' ');
    let size = fields
        .next()
        .and_then(|size| size.parse::<usize>().ok())
        .filter(|&size| size < after.len())
        .ok_or_else(|| bad(header))?;
    let is_file = fields.next() == Some("blob");
    let content = after[..size].to_vec();
    *rest = &after[size + 1..];
    Ok(is_file.then_some(content))
}

/// The line of a `--porcelain` push about a ref that was not updated.
fn rejection(report: &str) -> Option<&str> {
    report.lines().find(|line| line.starts_with('!'))
}

/// Whether a push failed because the branch had moved: seen by us beforehand, or by the
/// remote when another push got in between.
fn lost_the_race(report: &str) -> bool {
    let Some(line) = rejection(report) else {
        return false;
    };
    line.contains("[rejected]")
        || [
            "cannot lock ref",
            "failed to update ref",
            "incorrect old value",
            "reference already exists",
            "fetch first",
        ]
        .iter()
        .any(|reason| line.contains(reason))
}

/// Runs git with `input`, reading what it says at the same time so that neither side blocks.
fn piped(
    command: &mut Command,
    input: Vec<u8>,
    timeout: Option<Duration>,
) -> Result<Output, GitError> {
    let failed = |source: io::Error| match source.kind() {
        io::ErrorKind::NotFound => GitError::GitNotFound,
        _ => GitError::Io {
            path: PathBuf::from("git"),
            source,
        },
    };
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(failed)?;
    let mut stdin = child.stdin.take();
    let writer = thread::spawn(move || {
        if let Some(stdin) = &mut stdin {
            // A command that stopped reading has failed, and its status says so.
            let _ = stdin.write_all(&input);
        }
    });
    let stdout = child.stdout.take().map(drain);
    let stderr = child.stderr.take().map(drain);
    let deadline = timeout.map(|timeout| Instant::now() + timeout);
    let status = match deadline {
        None => child.wait().map_err(failed)?,
        Some(deadline) => loop {
            if let Some(status) = child.try_wait().map_err(failed)? {
                break status;
            }
            if Instant::now() >= deadline {
                stop(&mut child);
                return Err(GitError::TimedOut {
                    seconds: NETWORK_TIMEOUT.as_secs(),
                });
            }
            thread::sleep(POLL);
        },
    };
    let _ = writer.join();
    let collect = |reader: Option<thread::JoinHandle<Vec<u8>>>| {
        reader
            .and_then(|reader| reader.join().ok())
            .unwrap_or_default()
    };
    Ok(Output {
        status,
        stdout: collect(stdout),
        stderr: collect(stderr),
    })
}

fn drain(mut from: impl Read + Send + 'static) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut read = Vec::new();
        let _ = from.read_to_end(&mut read);
        read
    })
}

fn stop(child: &mut Child) {
    #[cfg(unix)]
    {
        let group = format!("-{}", child.id());
        let _ = Command::new("kill").args(["-KILL", "--", &group]).status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_moved_branch_counts_as_losing_the_race() {
        for lost in [
            "To x\n!\tabc:refs/heads/annals\t[rejected] (stale info)\nDone",
            "!\tabc:refs/heads/annals\t[remote rejected] (cannot lock ref 'refs/heads/annals': \
             is at 1 but expected 2)",
        ] {
            assert!(lost_the_race(lost), "{lost}");
        }
        for refused in [
            "!\tabc:refs/heads/annals\t[remote rejected] (protected branch hook declined)",
            "",
        ] {
            assert!(!lost_the_race(refused), "{refused}");
        }
    }

    #[test]
    fn batched_answers_are_taken_one_at_a_time() {
        let mut rest: &[u8] = b"1f blob 3\na\nb\nHEAD:x y missing\n2f blob 0\n\n";
        assert_eq!(batched(&mut rest).unwrap(), Some(b"a\nb".to_vec()));
        assert_eq!(batched(&mut rest).unwrap(), None);
        assert_eq!(batched(&mut rest).unwrap(), Some(Vec::new()));
        assert!(batched(&mut rest).is_err());
    }
}
