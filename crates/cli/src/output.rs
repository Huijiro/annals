//! How a command's answer reaches its caller (spec §10): Markdown in a terminal, the JSON of
//! the MCP tools otherwise, warnings on stderr, and the exit code.

use std::env;
use std::io::{self, IsTerminal as _, Write as _};
use std::process::{ExitCode, ExitStatus, Stdio};

use annals_core::ops::{Markdown, OpsError, Warning};
use serde::Serialize;

use crate::context::{Global, shell};

const DEFAULT_PAGER: &str = "less -FRX";

/// A command line that asks for something that cannot be done as written, found only once
/// the command was running. It exits like the ones `clap` rejects.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Usage(pub String);

pub fn failure(error: &anyhow::Error) -> ExitCode {
    // An operation's message already includes what caused it, which `{:#}` would repeat.
    if error.is::<OpsError>() {
        eprintln!("error: {error}");
    } else {
        eprintln!("error: {error:#}");
    }
    if error.is::<Usage>() {
        ExitCode::from(2)
    } else {
        ExitCode::FAILURE
    }
}

pub fn warn(warnings: &[Warning]) {
    for warning in warnings {
        eprintln!("warning: {}", warning.message);
    }
}

/// Prints the answer to a question, through the pager in a terminal.
pub fn show<T: Serialize + Markdown>(global: &Global, response: &T) -> anyhow::Result<()> {
    emit(global, response, true)
}

/// Prints what a command did.
pub fn report<T: Serialize + Markdown>(global: &Global, response: &T) -> anyhow::Result<()> {
    emit(global, response, false)
}

fn emit<T: Serialize + Markdown>(global: &Global, response: &T, long: bool) -> anyhow::Result<()> {
    warn(&response.meta().warnings);
    if global.json || !io::stdout().is_terminal() {
        let mut json = serde_json::to_string(response)?;
        json.push('\n');
        return Ok(print(&json)?);
    }
    let mut text = response.content();
    text.truncate(text.trim_end().len());
    text.push('\n');
    if long && !fits_screen(&text) && page(&text) {
        return Ok(());
    }
    Ok(print(&text)?)
}

fn print(text: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    match stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush())
    {
        // The reader, such as `head`, has seen enough.
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        done => done,
    }
}

/// Whether `text` fits the terminal as it is, so that a pager would only get in the way. An
/// unknown size counts as not fitting.
fn fits_screen(text: &str) -> bool {
    let Some((rows, columns)) = screen_size() else {
        return false;
    };
    let needed: usize = text
        .lines()
        .map(|line| line.chars().count().div_ceil(columns).max(1))
        .sum();
    // One row stays free for the prompt that follows.
    needed < rows
}

#[cfg(unix)]
fn screen_size() -> Option<(usize, usize)> {
    let mut size = libc::winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: TIOCGWINSZ only writes a `winsize` through the pointer, which is valid here.
    let done = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut size) };
    (done == 0 && size.ws_row > 0 && size.ws_col > 0)
        .then(|| (usize::from(size.ws_row), usize::from(size.ws_col)))
}

#[cfg(not(unix))]
fn screen_size() -> Option<(usize, usize)> {
    None
}

/// Shows `text` in `$PAGER`, else `less`. False when there is no pager to show it, which
/// leaves printing it to the caller.
fn page(text: &str) -> bool {
    let command = match env::var("PAGER") {
        Ok(pager) => pager,
        Err(env::VarError::NotPresent) => DEFAULT_PAGER.to_owned(),
        Err(env::VarError::NotUnicode(_)) => return false,
    };
    if command.trim().is_empty() {
        return false;
    }
    let mut pager = shell(&command, None);
    pager.stdin(Stdio::piped());
    // So that a plain `less` also leaves a short answer on the screen.
    if env::var_os("LESS").is_none() {
        pager.env("LESS", "FRX");
    }
    let Ok(mut child) = pager.spawn() else {
        return false;
    };
    if let Some(mut input) = child.stdin.take()
        && let Err(error) = input.write_all(text.as_bytes())
        // Quitting a pager early closes the pipe.
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        eprintln!("warning: could not write to the pager: {error}");
    }
    match child.wait() {
        Ok(status) => ran(status),
        Err(error) => {
            eprintln!("warning: could not wait for the pager: {error}");
            false
        }
    }
}

/// Whether the shell found the program it was asked to run.
fn ran(status: ExitStatus) -> bool {
    if cfg!(windows) {
        status.success()
    } else {
        !matches!(status.code(), Some(126 | 127))
    }
}
