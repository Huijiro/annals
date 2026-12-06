//! `mcp-docs export`: the Project as a plain Markdown tree (spec §10).

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail};
use mcp_docs_core::ops::{ExportRequest, Markdown, Meta};
use mcp_docs_core::store::Seq;
use serde::Serialize;

use crate::context::Global;
use crate::output::report;

#[derive(Debug, clap::Args)]
pub struct Args {
    /// Where to write the tree; it must be empty or not exist
    dir: PathBuf,
    /// Export the Project as it was after this Change Log entry
    #[arg(long, value_name = "SEQ", value_parser = clap::value_parser!(u64).range(1..))]
    as_of: Option<u64>,
    /// Write into a directory that already holds files, overwriting those in the way and
    /// leaving the rest
    #[arg(long)]
    force: bool,
}

#[derive(Debug, Serialize)]
struct Exported {
    #[serde(flatten)]
    meta: Meta,
    directory: String,
    files: Vec<String>,
}

impl Markdown for Exported {
    fn meta(&self) -> &Meta {
        &self.meta
    }

    fn content(&self) -> String {
        let as_of = self
            .meta
            .as_of
            .map_or_else(|| "empty".to_owned(), |seq| format!("as of entry {seq}"));
        let mut text = format!("Project {} · {as_of}\n\n", self.meta.project);
        // Writing to a String cannot fail.
        let _ = writeln!(
            text,
            "Exported {} file(s) to {}",
            self.files.len(),
            self.directory
        );
        text
    }
}

pub async fn run(global: &Global, args: Args) -> anyhow::Result<()> {
    if !args.force && holds_something(&args.dir)? {
        bail!(
            "{} is not empty. Name an empty directory, or pass --force to write into it",
            args.dir.display()
        );
    }
    let request = ExportRequest {
        repo_path: None,
        as_of: args.as_of.map(Seq),
    };
    let export = global.engine()?.export(&[], request).await?;
    let failed = |path: &Path| format!("cannot write {}", path.display());
    fs::create_dir_all(&args.dir).with_context(|| failed(&args.dir))?;
    let mut files = Vec::with_capacity(export.files.len());
    for file in export.files {
        let path = args.dir.join(&file.path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| failed(parent))?;
        }
        fs::write(&path, &file.text).with_context(|| failed(&path))?;
        files.push(file.path);
    }
    files.sort();
    report(
        global,
        &Exported {
            meta: export.meta,
            directory: args.dir.display().to_string(),
            files,
        },
    )
}

fn holds_something(dir: &Path) -> anyhow::Result<bool> {
    match fs::read_dir(dir) {
        Ok(mut entries) => Ok(entries.next().is_some()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("cannot export to {}", dir.display())),
    }
}
