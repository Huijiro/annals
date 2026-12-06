//! `mcp-docs move`: hand the Project over to another Store, then point this machine at it.

use anyhow::{Context as _, anyhow};
use mcp_docs_core::index::sqlite::SqliteIndex;
use mcp_docs_core::ops::{MoveRequest, MoveResponse, Warning, WarningCode};

use crate::context::Global;
use crate::output::report;
use crate::store_cmd;

#[derive(Debug, clap::Args)]
pub struct Args {
    /// The Store of the User Config to move the Project to
    #[arg(long, value_name = "STORE")]
    to: String,
    /// Delete what the old Store holds of the Project, keeping only its Change Log, which
    /// tells other machines where the Project went
    #[arg(long)]
    remove_source: bool,
}

pub async fn run(global: &Global, args: Args) -> anyhow::Result<()> {
    let settings = global.settings()?;
    let config = settings.config_path.clone().ok_or_else(|| {
        anyhow!("there is no home directory to keep the User Config in. Set HOME")
    })?;
    let engine = mcp_docs_core::ops::Engine::new(settings);
    let request = MoveRequest {
        repo_path: None,
        to: args.to,
        remove_source: args.remove_source,
    };
    let mut moved = engine.move_project(&[], request).await?;
    if let Err(error) = carry_index(&moved).await {
        moved.meta.warnings.push(Warning {
            code: WarningCode::IndexNotUpdated,
            message: format!(
                "the Index was not carried over, and will be built again from the new Store: \
                 {error}"
            ),
            document: None,
        });
    }
    let project = &moved.meta.project;
    store_cmd::map_project(&config, project, &moved.name).with_context(|| {
        format!(
            "the Project has been handed over, but the User Config was not updated. Add \
             `\"{project}\" = \"{}\"` under [projects] in {}",
            moved.name,
            config.display()
        )
    })?;
    report(global, &moved)
}

async fn carry_index(moved: &MoveResponse) -> anyhow::Result<()> {
    let (from, to) = moved.store_ids;
    let project = &moved.meta.project;
    SqliteIndex::adopt(
        &SqliteIndex::default_path(from, project)?,
        &SqliteIndex::default_path(to, project)?,
        project.clone(),
    )
    .await?;
    Ok(())
}
