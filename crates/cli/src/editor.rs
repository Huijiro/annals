//! Text composed in the user's editor. It stays in its temporary file until it has been
//! written to the Store, so that nothing typed is lost (spec §10).

use std::env;
use std::io::Write as _;
use std::path::Path;

use anyhow::{Context as _, anyhow, bail};
use tempfile::TempPath;

use crate::context::shell;

const DEFAULT_EDITOR: &str = if cfg!(windows) { "notepad" } else { "vi" };
const ABORTED: &str = "aborted: the text is empty or unchanged, so nothing was written";

pub struct Draft {
    file: TempPath,
    pub text: String,
}

/// Opens the editor on `initial`. Fails, leaving nothing behind, when the user saves nothing
/// new.
pub fn compose(initial: &str) -> anyhow::Result<Draft> {
    let mut file = tempfile::Builder::new()
        .prefix("mcp-docs-")
        .suffix(".md")
        .tempfile()
        .context("cannot create a temporary file to edit")?;
    file.write_all(initial.as_bytes())
        .context("cannot write the temporary file to edit")?;
    // Closed, because some editors replace the file rather than rewrite it.
    let mut draft = Draft {
        file: file.into_temp_path(),
        text: String::new(),
    };

    let editor = ["VISUAL", "EDITOR"]
        .into_iter()
        .filter_map(|name| env::var(name).ok())
        .find(|editor| !editor.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_EDITOR.to_owned());
    let status = shell(&editor, Some(&draft.file))
        .status()
        .with_context(|| format!("cannot run the editor {editor:?}; set $EDITOR"))?;
    let read = std::fs::read_to_string(&draft.file);
    if !status.success() {
        let error = anyhow!("the editor {editor:?} failed ({status}), so nothing was written");
        return Err(match read {
            Ok(text) if !unchanged(initial, &text) => draft.keep(error),
            _ => error,
        });
    }
    match read {
        Ok(text) => draft.text = text,
        Err(error) => {
            return Err(draft.keep(anyhow!("cannot read what the editor saved: {error}")));
        }
    }
    if draft.text.trim().is_empty() || unchanged(initial, &draft.text) {
        bail!(ABORTED);
    }
    Ok(draft)
}

/// Editors add and drop final newlines on their own.
fn unchanged(initial: &str, saved: &str) -> bool {
    saved.trim_end() == initial.trim_end()
}

impl Draft {
    /// Keeps the file because `error` stopped the text from being written, and says where it
    /// is.
    pub fn keep(self, error: anyhow::Error) -> anyhow::Error {
        let path: &Path = &self.file;
        let shown = path.display().to_string();
        match self.file.keep() {
            Ok(_) => anyhow!("{error}\nYour text is saved in {shown}"),
            Err(failed) => anyhow!(
                "{error}\nYour text could not be kept in {shown}: {failed}. It follows:\n{}",
                self.text
            ),
        }
    }
}
