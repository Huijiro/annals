//! `mcp-docs hook <name>`, what the installed git hooks run (spec §11). Git is never held
//! up: a hook has a few seconds, and whatever goes wrong it says so in a line and succeeds.
//! Only the pre-push hook in block mode, on a real finding, fails. Output goes to stderr, a
//! few lines written so that an agent running git can act on them.

use std::env;
use std::io::{self, IsTerminal as _};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use anyhow::{anyhow, bail};
use mcp_docs_core::ops::{AppendJournalRequest, Engine, PrePushMode, PushCheck, Settings};
use mcp_docs_git::{Hook, Repo};

use crate::context::Global;

const BUDGET: Duration = Duration::from_secs(3);
const MAX_LINES: usize = 10;
const LINE_LIMIT: usize = 240;
const GIT_SETTING: &str = "mcp-docs.prePush";

#[derive(Debug, clap::Args)]
pub struct Args {
    /// pre-push or post-commit
    name: String,
    /// What git passes to the hook
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    arguments: Vec<String>,
}

#[derive(Debug, Default)]
struct Outcome {
    lines: Vec<String>,
    /// Stop the push.
    block: bool,
}

impl Outcome {
    fn line(line: String) -> Self {
        Self {
            lines: vec![line],
            block: false,
        }
    }
}

pub async fn run(global: &Global, args: Args) -> anyhow::Result<()> {
    let Some(hook) = Hook::from_name(&args.name) else {
        say(&format!(
            "mcp-docs: there is no {:?} hook; nothing was done",
            args.name
        ));
        return Ok(());
    };
    give_up_after(hook, BUDGET);
    let done = match settings(global) {
        // A task of its own, so that even a panic leaves git alone.
        Ok(settings) => tokio::spawn(async move {
            match hook {
                Hook::PrePush => pre_push(settings).await,
                Hook::PostCommit => post_commit(settings).await,
            }
        })
        .await
        .unwrap_or_else(|error| Err(error.into())),
        Err(error) => Err(error.into()),
    };
    match done {
        Ok(outcome) => {
            for line in &outcome.lines {
                say(line);
            }
            if outcome.block {
                bail!(
                    "mcp-docs blocked the push. Update or repin the Documents above and push \
                     again, or skip the check with `git push --no-verify`"
                );
            }
        }
        Err(error) => say(&format!("mcp-docs: the {hook} hook was skipped: {error:#}")),
    }
    Ok(())
}

/// Ends the process, successfully, if the hook is still running after `budget`. A thread of
/// its own, so that nothing the hook is stuck on can keep it from firing.
fn give_up_after(hook: Hook, budget: Duration) {
    thread::spawn(move || {
        thread::sleep(budget);
        say(&format!(
            "mcp-docs: the {hook} hook gave up after {} s; git carries on",
            budget.as_secs()
        ));
        std::process::exit(0);
    });
}

/// One line on stderr, however the message was written.
fn say(message: &str) {
    let line = message.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(LINE_LIMIT) {
        Some((end, _)) => eprintln!("{}…", &line[..end]),
        None => eprintln!("{line}"),
    }
}

fn settings(global: &Global) -> io::Result<Settings> {
    let mut settings = global.settings()?;
    // Nobody is there to answer a prompt, and there is no time for housekeeping.
    Arc::make_mut(&mut settings.host).cached_only = true;
    settings.sweep_stamps = None;
    Ok(settings)
}

/// The files being pushed. git gives them on stdin; pre-commit keeps that to itself and
/// sets variables instead.
fn pushed(repo: &Repo) -> anyhow::Result<Vec<std::path::PathBuf>> {
    if env::var_os("PRE_COMMIT").is_some() {
        let zero = "0".repeat(40);
        let from = env::var("PRE_COMMIT_FROM_REF").unwrap_or(zero);
        let to = env::var("PRE_COMMIT_TO_REF").unwrap_or_else(|_| "HEAD".to_owned());
        return Ok(repo.changed_files(&from, &to)?);
    }
    if io::stdin().is_terminal() {
        bail!("it reads what is being pushed from stdin, as git writes it");
    }
    Ok(repo.pushed_files(&io::read_to_string(io::stdin())?)?)
}

async fn pre_push(settings: Settings) -> anyhow::Result<Outcome> {
    let repo = Repo::discover(&settings.cwd)?;
    let changed = {
        let repo = repo.clone();
        tokio::task::spawn_blocking(move || pushed(&repo)).await??
    };
    if changed.is_empty() {
        return Ok(Outcome::default());
    }
    let engine = Engine::new(settings);
    let Some(check) = engine.check_push(&changed).await? else {
        return Ok(Outcome::line(
            "mcp-docs: no local Index yet, so stale Documents were not checked; `mcp-docs brief` \
             builds it"
                .to_owned(),
        ));
    };
    if check.stale.is_empty() {
        return Ok(Outcome::default());
    }
    let (mode, complaint) = match mode(&repo, &engine) {
        Ok(mode) => (mode, None),
        Err(error) => (PrePushMode::Warn, Some(format!("mcp-docs: {error:#}"))),
    };
    Ok(report(&check, mode == PrePushMode::Block, complaint))
}

/// `git config mcp-docs.prePush`, else `hooks.pre_push` of the User Config. The Project
/// Config holds identity only (ADR 0004).
fn mode(repo: &Repo, engine: &Engine) -> anyhow::Result<PrePushMode> {
    match repo.config(GIT_SETTING)?.as_deref() {
        Some("block") => Ok(PrePushMode::Block),
        Some("warn") => Ok(PrePushMode::Warn),
        Some(other) => Err(anyhow!(
            "git config {GIT_SETTING} is {other:?}; use warn or block"
        )),
        None => Ok(engine.configured_pre_push()?.unwrap_or_default()),
    }
}

fn report(check: &PushCheck, block: bool, complaint: Option<String>) -> Outcome {
    let mut lines: Vec<String> = complaint.into_iter().collect();
    lines.push(format!(
        "mcp-docs: {} Document(s) no longer match files in this push (Index as of entry {}):",
        check.stale.len(),
        check.as_of
    ));
    // Blocking takes a line of its own.
    let room = MAX_LINES - lines.len() - usize::from(block);
    let shown = if check.stale.len() > room {
        room - 1
    } else {
        check.stale.len()
    };
    lines.extend(check.stale[..shown].iter().map(|stale| {
        format!(
            "mcp-docs: {document} → {paths} (read: mcp-docs read {document}; re-pin or update)",
            document = stale.document,
            paths = stale.paths
        )
    }));
    let left = check.stale.len() - shown;
    if left > 0 {
        lines.push(format!(
            "mcp-docs: +{left} more (list them: mcp-docs search --stale-only)"
        ));
    }
    Outcome { lines, block }
}

async fn post_commit(settings: Settings) -> anyhow::Result<Outcome> {
    let repo = Repo::discover(&settings.cwd)?;
    let (branch, commit) = tokio::task::spawn_blocking(move || {
        Ok::<_, mcp_docs_git::GitError>((repo.current_branch()?, repo.commit_summary("HEAD")?))
    })
    .await??;
    if branch.is_none() {
        return Ok(Outcome::line(format!(
            "mcp-docs: detached HEAD, so no Journal Entry for {}",
            commit.short
        )));
    }
    let mut body = format!("Commit {}: {}\n", commit.short, commit.subject);
    if !commit.stat.is_empty() {
        body.push_str(&format!("\n{}\n", commit.stat));
    }
    let request = AppendJournalRequest {
        body,
        ..AppendJournalRequest::default()
    };
    Ok(Outcome::line(
        match Engine::new(settings).append_journal(&[], request).await {
            Ok(written) => format!(
                "mcp-docs: journalled {} in {}",
                commit.short, written.document
            ),
            Err(error) => format!("mcp-docs: no Journal Entry for {}: {error}", commit.short),
        },
    ))
}

#[cfg(test)]
mod tests {
    use mcp_docs_core::ops::StaleDocument;
    use mcp_docs_core::store::Seq;

    use super::*;

    #[test]
    fn a_report_never_runs_past_its_lines() {
        let check = |count: usize| PushCheck {
            as_of: Seq(7),
            stale: (0..count)
                .map(|n| StaleDocument {
                    document: format!("doc/d{n}"),
                    paths: "src/a.rs changed".to_owned(),
                })
                .collect(),
        };
        for count in [1, 8, 9, 40] {
            for block in [false, true] {
                let outcome = report(&check(count), block, None);
                // A blocked push adds the error line.
                assert!(outcome.lines.len() + usize::from(block) <= MAX_LINES);
            }
        }
        let outcome = report(&check(40), false, None);
        assert_eq!(outcome.lines.len(), MAX_LINES);
        assert!(outcome.lines[9].contains("+32 more"), "{:?}", outcome.lines);
        assert_eq!(report(&check(9), false, None).lines.len(), 10);
    }
}
