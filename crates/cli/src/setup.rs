//! `annals setup` (spec §11): the Project Config, the agent skill, the instruction line,
//! MCP registration and git hooks. Everything is planned before anything is written, so that
//! `--check` is the same run without the writing. It never commits.

mod instructions;
mod mcp;
pub mod skill;

use std::fs;
use std::io::{self, BufRead as _, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};

use annals_core::ops::{Engine, PROJECT_CONFIG, ProjectConfig};
use annals_core::store::ProjectId;
use annals_git::{Hook, HookManager, HookState, Repo};
use anyhow::{Context as _, bail};

use crate::context::Global;

const REQUIRED: &str = "store = \"required\"\n";
const COMMIT_MESSAGE: &str = "Set up annals agent memory";

#[derive(Debug, clap::Args)]
pub struct Args {
    /// Report what is out of date, write nothing, and exit with a failure if anything is
    #[arg(long)]
    check: bool,
    /// Ask nothing: register the MCP server and install the pre-push hook
    #[arg(long)]
    yes: bool,
    /// Leave MCP registration alone
    #[arg(long)]
    no_mcp: bool,
    /// Leave git hooks alone
    #[arg(long, conflicts_with = "hooks")]
    no_hooks: bool,
    /// The hooks to install: pre-push, post-commit
    #[arg(long, value_delimiter = ',', value_name = "HOOK", value_parser = hook)]
    hooks: Vec<Hook>,
    /// The Project id for a new Project Config, instead of the repository's name
    #[arg(long, value_name = "ID")]
    project: Option<String>,
    /// Have every checkout fail until its machine has a Store configured, instead of quietly
    /// keeping memory of its own inside the repository
    #[arg(long)]
    require_store: bool,
}

fn hook(name: &str) -> Result<Hook, String> {
    Hook::from_name(name).ok_or_else(|| "the hooks are pre-push and post-commit".to_owned())
}

enum Step {
    File {
        path: PathBuf,
        content: String,
        exists: bool,
    },
    Mcp(mcp::Client),
    /// Planned again when written, since two hooks may share a file.
    Hook(Hook),
}

#[derive(Default)]
pub struct Plan {
    steps: Vec<Step>,
    notes: Vec<String>,
    /// What is out of date but is the user's to bring up to date.
    pending: Vec<String>,
}

impl Plan {
    fn file(&mut self, path: PathBuf, content: String, exists: bool) {
        self.steps.push(Step::File {
            path,
            content,
            exists,
        });
    }

    fn note(&mut self, note: String) {
        self.notes.push(note);
    }

    fn pending(&mut self, pending: String) {
        self.pending.push(pending);
    }
}

fn read_optional(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub async fn run(global: &Global, args: Args) -> anyhow::Result<()> {
    let mut settings = global.settings()?;
    // Only looking at the Store: setup never creates or writes one.
    settings.read_only = true;
    let repo = Repo::discover(&settings.cwd)?;
    let root = repo.root().to_owned();
    let interactive =
        !args.check && !args.yes && io::stdin().is_terminal() && io::stderr().is_terminal();
    let mut plan = Plan::default();

    let project =
        project_config(&Engine::new(settings), &root, &args, interactive, &mut plan).await?;
    let register = wants_mcp(&root, &args, interactive, &mut plan)?;
    // `.mcp.json` is Claude Code's file, so its presence means Claude Code is used here.
    let claude = register.contains(&mcp::Client::Claude)
        || [".claude", "CLAUDE.md", mcp::FILE]
            .iter()
            .any(|name| root.join(name).exists());
    skill::plan(&root, claude, &mut plan)?;
    instructions::plan(&root, &mut plan)?;
    plan.steps.extend(register.into_iter().map(Step::Mcp));
    let manager = repo.hook_manager()?;
    plan_hooks(&repo, &manager, &args, interactive, &mut plan)?;

    println!("Project: {project}");
    if args.check {
        return check(&root, &repo, &manager, plan);
    }
    apply(&repo, &manager, plan)
}

/// The Project id, planning the Project Config if the repository has none.
async fn project_config(
    engine: &Engine,
    root: &Path,
    args: &Args,
    interactive: bool,
    plan: &mut Plan,
) -> anyhow::Result<ProjectId> {
    let requested = args.project.as_deref().map(ProjectId::new).transpose()?;
    if let Some(config) = ProjectConfig::load(root)? {
        if requested.is_some_and(|id| id != config.project) {
            bail!(
                "{PROJECT_CONFIG} already names the Project {:?}. Edit it by hand to rename the \
                 Project, whose memory stays under the old id",
                config.project.as_str()
            );
        }
        if args.require_store && !config.requires_store() {
            engine.require_store(&config.project).await?;
            let path = root.join(PROJECT_CONFIG);
            let mut text = fs::read_to_string(&path)
                .with_context(|| format!("cannot read {PROJECT_CONFIG}"))?;
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            // The file has no tables, so a key at its end is a key of its own.
            text.push_str(REQUIRED);
            plan.file(path, text, true);
        }
        return Ok(config.project);
    }
    let id = match requested {
        Some(id) => id,
        None => {
            let proposed = engine.propose_project_id().await?;
            if interactive {
                ProjectId::new(ask_value("Project id", proposed.as_str())?)?
            } else {
                proposed
            }
        }
    };
    let store = engine.check_project_id(&id, args.require_store).await?;
    plan.note(format!("the Project's memory is in the Store at {store}"));
    let required = if args.require_store { REQUIRED } else { "" };
    let value = toml::Value::String(id.as_str().to_owned());
    plan.file(
        root.join(PROJECT_CONFIG),
        format!("project = {value}\n{required}"),
        false,
    );
    Ok(id)
}

/// The agents to register the MCP server with.
fn wants_mcp(
    root: &Path,
    args: &Args,
    interactive: bool,
    plan: &mut Plan,
) -> anyhow::Result<Vec<mcp::Client>> {
    let mut missing = Vec::new();
    if !args.no_mcp {
        for client in mcp::Client::used_in(root) {
            if !client.registered(root)? {
                missing.push(client);
            }
        }
    }
    if missing.is_empty() {
        return Ok(missing);
    }
    let wanted =
        args.yes || interactive && ask("Register the MCP server for this repository?", true)?;
    if !wanted {
        let files: Vec<&str> = missing.iter().map(|client| client.file()).collect();
        plan.note(format!(
            "the MCP server is not registered in {} (optional): pass --yes, or for Claude Code \
             run `{}`",
            files.join(", "),
            mcp::COMMAND
        ));
        missing.clear();
    }
    Ok(missing)
}

fn plan_hooks(
    repo: &Repo,
    manager: &HookManager,
    args: &Args,
    interactive: bool,
    plan: &mut Plan,
) -> anyhow::Result<()> {
    if args.no_hooks {
        return Ok(());
    }
    for hook in Hook::ALL {
        let install = repo.plan_hook(manager, hook)?;
        let by_default = hook == Hook::PrePush;
        // Naming hooks with `--hooks` picks exactly those.
        let requested = if args.hooks.is_empty() {
            args.yes && by_default
        } else {
            args.hooks.contains(&hook)
        };
        let offered = |question: &str| -> io::Result<bool> {
            Ok(requested || args.hooks.is_empty() && interactive && ask(question, by_default)?)
        };
        let question = match hook {
            Hook::PrePush => "Install the pre-push hook, which warns about stale Documents?",
            Hook::PostCommit => "Install the post-commit hook, a Journal Entry for each commit?",
        };
        match install.state {
            HookState::Current => {}
            // What is installed is ours to keep up to date.
            HookState::Outdated => plan.steps.push(Step::Hook(hook)),
            HookState::Absent => {
                if offered(question)? {
                    plan.steps.push(Step::Hook(hook));
                } else {
                    plan.note(format!(
                        "the {hook} hook is not installed (optional): pass --hooks {hook}"
                    ));
                }
            }
            HookState::Manual(reason) => {
                if requested || args.hooks.is_empty() && by_default {
                    plan.note(format!("the {hook} hook was not installed: {reason}"));
                }
            }
        }
    }
    Ok(())
}

fn shown<'a>(root: &Path, path: &'a Path) -> &'a Path {
    path.strip_prefix(root).unwrap_or(path)
}

fn check(root: &Path, repo: &Repo, manager: &HookManager, plan: Plan) -> anyhow::Result<()> {
    let outdated = !plan.steps.is_empty() || !plan.pending.is_empty();
    if !plan.steps.is_empty() {
        println!("Would change:");
    }
    for step in &plan.steps {
        match step {
            Step::File { path, exists, .. } => {
                println!("  {} {}", verb(*exists), shown(root, path).display());
            }
            Step::Mcp(client) => println!("  register the MCP server in {}", client.file()),
            Step::Hook(hook) => {
                let install = repo.plan_hook(manager, *hook)?;
                println!(
                    "  install the {hook} hook in {}",
                    shown(root, &install.file).display()
                );
            }
        }
    }
    list("To do by hand:", &plan.pending);
    list("Notes:", &plan.notes);
    if outdated {
        bail!("setup is out of date. Run `annals setup`");
    }
    println!("Everything is up to date.");
    Ok(())
}

fn verb(exists: bool) -> &'static str {
    if exists { "update" } else { "create" }
}

fn list(heading: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }
    println!("{heading}");
    for item in items {
        println!("  - {item}");
    }
}

fn apply(repo: &Repo, manager: &HookManager, mut plan: Plan) -> anyhow::Result<()> {
    let root = repo.root();
    if plan.steps.is_empty() {
        println!("Nothing to change.");
    } else {
        println!("Changed:");
    }
    // Files of the worktree that belong in a commit.
    let mut changed: Vec<PathBuf> = Vec::new();
    for step in std::mem::take(&mut plan.steps) {
        match step {
            Step::File {
                path,
                content,
                exists,
            } => {
                write(&path, &content)
                    .with_context(|| format!("cannot write {}", path.display()))?;
                println!("  {}d {}", verb(exists), shown(root, &path).display());
                if path.extension().is_none_or(|extension| extension != "new") {
                    changed.push(path);
                }
            }
            Step::Mcp(client) => {
                if let Some(note) = client.register(root)? {
                    plan.note(note);
                }
                println!("  registered the MCP server in {}", client.file());
                changed.push(root.join(client.file()));
            }
            Step::Hook(hook) => {
                let install = repo.plan_hook(manager, hook)?;
                install.write()?;
                let shared = if install.in_worktree {
                    ""
                } else {
                    " (not committed; shared by the worktrees of this clone)"
                };
                println!(
                    "  installed the {hook} hook in {}{shared}",
                    shown(root, &install.file).display()
                );
                if let Some(follow_up) = &install.follow_up {
                    plan.note(format!("for the {hook} hook: {follow_up}"));
                }
                if install.in_worktree && !changed.contains(&install.file) {
                    changed.push(install.file);
                }
            }
        }
    }
    let mut commit = Vec::new();
    for path in &changed {
        let relative = shown(root, path);
        if repo.is_ignored(relative)? {
            plan.note(format!(
                "git ignores {}, so it stays on this machine",
                relative.display()
            ));
        } else {
            commit.push(quoted(&relative.to_string_lossy()));
        }
    }
    list("To do by hand:", &plan.pending);
    list("Notes:", &plan.notes);
    if !commit.is_empty() {
        println!("Suggested commit (setup never commits):");
        println!("  git add -- {}", commit.join(" "));
        println!("  git commit -m \"{COMMIT_MESSAGE}\"");
    }
    Ok(())
}

fn write(path: &Path, content: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)
}

/// A path as one word of a shell command.
fn quoted(path: &str) -> String {
    let plain = path
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_'));
    if plain {
        path.to_owned()
    } else {
        format!("'{}'", path.replace('\'', "'\\''"))
    }
}

fn answer(question: &str) -> io::Result<String> {
    let mut stderr = io::stderr().lock();
    write!(stderr, "{question} ")?;
    stderr.flush()?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

fn ask(question: &str, default: bool) -> io::Result<bool> {
    let choices = if default { "[Y/n]" } else { "[y/N]" };
    loop {
        match answer(&format!("{question} {choices}"))?
            .to_lowercase()
            .as_str()
        {
            "" => return Ok(default),
            "y" | "yes" => return Ok(true),
            "n" | "no" => return Ok(false),
            _ => {}
        }
    }
}

fn ask_value(question: &str, default: &str) -> io::Result<String> {
    let given = answer(&format!("{question} [{default}]:"))?;
    Ok(if given.is_empty() {
        default.to_owned()
    } else {
        given
    })
}
