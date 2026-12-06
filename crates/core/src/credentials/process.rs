//! Running another program for credentials. The rules come from observed failures
//! (docs/research/credential-sources.md): tools hang on an open stdin, prompt on the controlling
//! terminal, change which credentials they use with the working directory, and never time out.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};

use super::host::Host;

/// How long a credential command may run (spec §8).
pub(super) const TIMEOUT: Duration = Duration::from_secs(10);
const OUTPUT_LIMIT: usize = 1 << 20;
const STDERR_SHOWN: usize = 600;
/// How long a finished command's pipes may stay open, as when it leaves a daemon behind.
const DRAIN: Duration = Duration::from_millis(500);

#[derive(Debug)]
pub(super) struct Output {
    pub status: ExitStatus,
    /// Secret: parse it, never show it.
    pub stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl Output {
    /// What the command said, made safe to show: no escape sequences and not too long.
    pub fn complaint(&self) -> String {
        sanitise(&String::from_utf8_lossy(&self.stderr))
    }

    /// "it exited with status 1: …"
    pub fn failure(&self) -> String {
        let status = self.status.code().map_or_else(
            || "was killed".to_owned(),
            |code| format!("exited with status {code}"),
        );
        match self.complaint() {
            said if said.is_empty() => format!("it {status}"),
            said => format!("it {status}: {said}"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum RunError {
    #[error("{0:?} was not found on PATH")]
    NotFound(String),
    #[error("{0:?} must be a program name or an absolute path")]
    Relative(String),
    #[error("it could not be run: {0}")]
    Io(#[from] io::Error),
    #[error(
        "it did not finish within {} seconds, and was stopped. It may be waiting for an unlock \
         or approval dialog", .0.as_secs()
    )]
    TimedOut(Duration),
    #[error("it printed more than {OUTPUT_LIMIT} bytes")]
    TooMuchOutput,
}

/// Runs `argv` with empty stdin, in a new session so that there is no terminal to prompt on,
/// from the home directory, and kills the whole process group after `timeout`.
pub(super) async fn run(
    host: &Host,
    argv: &[&str],
    extra: &[(&str, &str)],
    timeout: Duration,
) -> Result<Output, RunError> {
    let Some((program, arguments)) = argv.split_first() else {
        return Err(RunError::NotFound(String::new()));
    };
    let path = resolve(host, program)?;
    let mut command = Command::new(path);
    command
        .args(arguments)
        .env_clear()
        .envs(&host.vars)
        .envs(extra.iter().copied())
        .current_dir(&host.home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    detach(&mut command);
    let child = command.spawn()?;
    // Dropped on timeout, or if the whole request is abandoned.
    let mut group = Group(child.id());
    let output = tokio::time::timeout(timeout, collect(child))
        .await
        .map_err(|_| RunError::TimedOut(timeout))??;
    group.0 = None;
    Ok(output)
}

async fn collect(mut child: Child) -> Result<Output, RunError> {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let status = {
        let (out, err) = (child.stdout.take(), child.stderr.take());
        let reading = async {
            tokio::try_join!(read_capped(out, &mut stdout), read_capped(err, &mut stderr))
        };
        tokio::pin!(reading);
        let mut read = false;
        let status = loop {
            tokio::select! {
                status = child.wait() => break status?,
                done = &mut reading, if !read => {
                    done?;
                    read = true;
                }
            }
        };
        if !read && let Ok(done) = tokio::time::timeout(DRAIN, &mut reading).await {
            done?;
        }
        status
    };
    if stdout.len() > OUTPUT_LIMIT {
        return Err(RunError::TooMuchOutput);
    }
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// Reads to the end, keeping one byte more than the limit so that excess is noticed, and
/// draining the rest so that the command is not blocked on a full pipe.
async fn read_capped(source: Option<impl AsyncRead + Unpin>, into: &mut Vec<u8>) -> io::Result<()> {
    let Some(mut source) = source else {
        return Ok(());
    };
    let mut chunk = [0; 4096];
    loop {
        let read = source.read(&mut chunk).await?;
        if read == 0 {
            return Ok(());
        }
        let room = (OUTPUT_LIMIT + 1).saturating_sub(into.len());
        into.extend_from_slice(&chunk[..read.min(room)]);
    }
}

/// Finds the program on PATH ourselves: relative entries and `node_modules` depend on where one
/// stands, and would let a repository supply the program that is asked for credentials.
fn resolve(host: &Host, program: &str) -> Result<PathBuf, RunError> {
    let named = Path::new(program);
    if named.is_absolute() {
        return Ok(named.to_owned());
    }
    if named.components().count() != 1 {
        return Err(RunError::Relative(program.to_owned()));
    }
    let search = host
        .vars
        .get(OsStr::new("PATH"))
        .cloned()
        .unwrap_or_else(OsString::new);
    std::env::split_paths(&search)
        .filter(|dir| {
            dir.is_absolute()
                && !dir
                    .components()
                    .any(|part| part == Component::Normal(OsStr::new("node_modules")))
        })
        .flat_map(|dir| candidates(&dir, program))
        .find(|path| runnable(path))
        .ok_or_else(|| RunError::NotFound(program.to_owned()))
}

#[cfg(windows)]
fn candidates(dir: &Path, program: &str) -> Vec<PathBuf> {
    ["exe", "cmd", "bat"]
        .iter()
        .map(|extension| dir.join(format!("{program}.{extension}")))
        .collect()
}

#[cfg(not(windows))]
fn candidates(dir: &Path, program: &str) -> Vec<PathBuf> {
    vec![dir.join(program)]
}

fn runnable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    metadata.is_file()
}

/// Closing stdin is not enough: some prompts open `/dev/tty`, which a new session does not have.
#[cfg(unix)]
fn detach(command: &mut Command) {
    // SAFETY: the closure runs between fork and exec, and `setsid` is async-signal-safe and
    // touches no memory of ours.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
}

#[cfg(windows)]
fn detach(command: &mut Command) {
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
}

/// Kills the command's process group when dropped, so that nothing it started lingers. On
/// Windows only the command itself is killed, by `kill_on_drop`.
struct Group(Option<u32>);

impl Drop for Group {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(id) = self.0
            && let Ok(group) = libc::pid_t::try_from(id)
        {
            // SAFETY: `killpg` takes no pointers. It fails harmlessly if the group is gone.
            unsafe {
                libc::killpg(group, libc::SIGKILL);
            }
        }
    }
}

fn sanitise(text: &str) -> String {
    let mut clean = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // A CSI sequence ends at its first letter; anything else is one character long.
            if chars.next() == Some('[') {
                chars.find(char::is_ascii_alphabetic);
            }
        } else if c.is_whitespace() {
            if !clean.is_empty() && !clean.ends_with(' ') {
                clean.push(' ');
            }
        } else if !c.is_control() {
            clean.push(c);
        }
    }
    let clean = clean.trim_end();
    match clean.char_indices().nth(STDERR_SHOWN) {
        Some((end, _)) => format!("{}…", &clean[..end]),
        None => clean.to_owned(),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::credentials::CacheLocation;

    fn host(home: &Path) -> Host {
        Host {
            vars: BTreeMap::from([("PATH".into(), "/usr/bin:/bin".into())]),
            home: home.to_owned(),
            cloudflare_api: String::new(),
            cache: CacheLocation::Off,
            cached_only: false,
        }
    }

    async fn shell(script: &str, timeout: Duration) -> Result<Output, RunError> {
        let home = tempfile::tempdir().unwrap();
        run(&host(home.path()), &["sh", "-c", script], &[], timeout).await
    }

    #[tokio::test]
    async fn commands_get_no_input_and_no_terminal() {
        // `cat` ends at once on a null stdin; opening /dev/tty fails without a session terminal.
        let output = shell(
            "cat; if (: </dev/tty) 2>/dev/null; then echo terminal; else echo none; fi; pwd",
            Duration::from_secs(10),
        )
        .await
        .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.starts_with("none\n"), "{text}");
    }

    #[tokio::test]
    async fn a_hung_command_and_its_children_are_killed() {
        let home = tempfile::tempdir().unwrap();
        let marker = home.path().join("survived");
        let script = format!("(sleep 1; touch '{}') & sleep 30", marker.display());
        let error = run(
            &host(home.path()),
            &["sh", "-c", &script],
            &[],
            Duration::from_millis(200),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, RunError::TimedOut(_)), "{error}");
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn a_daemon_holding_the_pipes_does_not_stall_the_result() {
        let output = shell("echo done; sleep 20 &", Duration::from_secs(10))
            .await
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"done\n");
    }

    #[tokio::test]
    async fn complaints_are_cleaned_and_capped() {
        let output = shell(
            "printf '\\033[31mred\\033[0m\\n\\n  line %01000d' 0 >&2; exit 3",
            Duration::from_secs(10),
        )
        .await
        .unwrap();
        let failure = output.failure();
        assert!(
            failure.starts_with("it exited with status 3: red line 000"),
            "{failure}"
        );
        assert!(failure.ends_with('…') && failure.len() < 700, "{failure}");
    }

    #[tokio::test]
    async fn endless_output_is_refused() {
        let error = shell("head -c 3000000 /dev/zero", Duration::from_secs(10))
            .await
            .unwrap_err();
        assert!(matches!(error, RunError::TooMuchOutput), "{error}");
    }

    #[tokio::test]
    async fn repository_programs_are_never_found() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let local = home.path().join("node_modules/.bin");
        std::fs::create_dir_all(&local).unwrap();
        let planted = local.join("THISISAVERYOBVIOUSTESTPROGRAM");
        std::fs::write(&planted, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut host = host(home.path());
        let search = format!("{}:.:node_modules/.bin", local.display());
        host.vars.insert("PATH".into(), search.into());
        for program in ["THISISAVERYOBVIOUSTESTPROGRAM", "./x"] {
            let error = run(&host, &[program], &[], Duration::from_secs(1))
                .await
                .unwrap_err();
            assert!(
                matches!(error, RunError::NotFound(_) | RunError::Relative(_)),
                "{error}"
            );
        }
    }
}
