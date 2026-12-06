//! Registering the MCP server for the Project, in the `.mcp.json` Claude Code reads.

use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context as _, bail};
use serde_json::{Map, Value, json};

use super::read_optional;

pub const FILE: &str = ".mcp.json";
const SERVER: &str = "mcp-docs";
pub const COMMAND: &str = "claude mcp add --scope project mcp-docs -- mcp-docs serve";

fn servers(root: &Path) -> anyhow::Result<Map<String, Value>> {
    let path = root.join(FILE);
    let Some(text) = read_optional(&path).with_context(|| format!("cannot read {FILE}"))? else {
        return Ok(Map::new());
    };
    match serde_json::from_str(&text) {
        Ok(Value::Object(file)) => Ok(file),
        _ => bail!("{FILE} is not a JSON object. Fix it, or run setup with --no-mcp"),
    }
}

pub fn registered(root: &Path) -> anyhow::Result<bool> {
    Ok(servers(root)?
        .get("mcpServers")
        .is_some_and(|servers| servers.get(SERVER).is_some()))
}

/// Registers through `claude` when it is installed, and otherwise writes the file. Returns
/// what the user should know about how it went.
pub fn register(root: &Path) -> anyhow::Result<Option<String>> {
    let failure = match claude() {
        Some(claude) => {
            let ran = Command::new(claude)
                .args([
                    "mcp", "add", "--scope", "project", SERVER, "--", SERVER, "serve",
                ])
                .current_dir(root)
                .stdin(Stdio::null())
                .output();
            match ran {
                Ok(output) if output.status.success() && registered(root)? => return Ok(None),
                Ok(output) => Some(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
                Err(error) => Some(error.to_string()),
            }
        }
        None => None,
    };
    let mut file = servers(root)?;
    let servers = file
        .entry("mcpServers")
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(servers) = servers else {
        bail!("`mcpServers` in {FILE} is not an object. Fix it, or run setup with --no-mcp");
    };
    servers.insert(
        SERVER.to_owned(),
        json!({"type": "stdio", "command": SERVER, "args": ["serve"]}),
    );
    let mut text = serde_json::to_string_pretty(&file)?;
    text.push('\n');
    std::fs::write(root.join(FILE), text).with_context(|| format!("cannot write {FILE}"))?;
    Ok(failure.map(|failure| {
        format!(
            "`{COMMAND}` did not register the server, so {FILE} was written directly: {failure}"
        )
    }))
}

fn claude() -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) {
        &["claude.exe", "claude.cmd"]
    } else {
        &["claude"]
    };
    env::split_paths(&env::var_os("PATH")?)
        .flat_map(|directory| names.iter().map(move |name| directory.join(name)))
        .find(|path| path.is_file())
}
