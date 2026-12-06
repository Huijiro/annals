//! What every command shares: the global flags and the [`Engine`] they configure.

use std::io;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Arc;

use mcp_docs_core::index::Index;
use mcp_docs_core::index::sqlite::SqliteIndex;
use mcp_docs_core::ops::{Engine, IndexFactory, Settings};

#[derive(Debug, clap::Args)]
pub struct Global {
    /// A directory inside the repository concerned, instead of the current one
    #[arg(long, global = true, value_name = "PATH")]
    repo: Option<PathBuf>,
    /// Print JSON even in a terminal
    #[arg(long, global = true)]
    pub json: bool,
}

impl Global {
    pub fn settings(&self) -> io::Result<Settings> {
        let mut cwd = std::env::current_dir()?;
        if let Some(repo) = &self.repo {
            cwd.push(repo);
        }
        let mut settings = Settings::new(cwd, index_factory());
        settings.skill_version = Some(crate::setup::skill::VERSION);
        Ok(settings)
    }

    pub fn engine(&self) -> io::Result<Engine> {
        Ok(Engine::new(self.settings()?))
    }
}

fn index_factory() -> IndexFactory {
    Arc::new(|store, project| {
        Box::pin(async move {
            let path = SqliteIndex::default_path(store, &project)?;
            let index: Arc<dyn Index> = Arc::new(SqliteIndex::open(path, project).await?);
            Ok(index)
        })
    })
}

/// A command line as the user wrote it in `$EDITOR` or `$PAGER`, run by the platform's
/// shell, with `file` as its last argument.
pub fn shell(command: &str, file: Option<&Path>) -> process::Command {
    #[cfg(not(windows))]
    {
        let mut shell = process::Command::new("sh");
        shell.arg("-c");
        match file {
            Some(file) => shell.arg(format!("{command} \"$@\"")).arg("sh").arg(file),
            None => shell.arg(command),
        };
        shell
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;

        let file = file.map_or_else(String::new, |file| format!(" \"{}\"", file.display()));
        let mut shell = process::Command::new("cmd");
        // `cmd` has its own quoting rules, which the usual argument escaping would break.
        shell.raw_arg(format!("/S /C \"{command}{file}\""));
        shell
    }
}
