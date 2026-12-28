//! Registering the MCP server for the Project with the agents used in the repository, each in
//! the file it reads: `.mcp.json` for Claude Code, `.cursor/mcp.json` for Cursor and
//! `.codex/config.toml` for Codex.

use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context as _, anyhow, bail};
use serde_json::{Map, Value, json};
use toml_edit::{Array, DocumentMut, Item, Table, value};

use super::read_optional;

pub const FILE: &str = ".mcp.json";
const SERVER: &str = "annals";
const CODEX_SERVERS: &str = "mcp_servers";
pub const COMMAND: &str = "claude mcp add --scope project annals -- annals serve";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Client {
    Claude,
    Cursor,
    Codex,
}

impl Client {
    /// Claude Code always, and the others where their folder says they are used.
    pub fn used_in(root: &Path) -> Vec<Self> {
        let mut clients = vec![Self::Claude];
        for (folder, client) in [(".cursor", Self::Cursor), (".codex", Self::Codex)] {
            if root.join(folder).is_dir() {
                clients.push(client);
            }
        }
        clients
    }

    pub fn file(self) -> &'static str {
        match self {
            Self::Claude => FILE,
            Self::Cursor => ".cursor/mcp.json",
            Self::Codex => ".codex/config.toml",
        }
    }

    pub fn registered(self, root: &Path) -> anyhow::Result<bool> {
        Ok(match self {
            Self::Claude | Self::Cursor => servers(root, self.file())?
                .get("mcpServers")
                .is_some_and(|servers| servers.get(SERVER).is_some()),
            Self::Codex => codex(root)?
                .get(CODEX_SERVERS)
                .is_some_and(|servers| servers.get(SERVER).is_some()),
        })
    }

    /// Returns what the user should know about how it went.
    pub fn register(self, root: &Path) -> anyhow::Result<Option<String>> {
        match self {
            Self::Claude => register_claude(root),
            Self::Cursor => {
                add_server(
                    root,
                    self.file(),
                    json!({"command": SERVER, "args": ["serve"]}),
                )?;
                Ok(None)
            }
            Self::Codex => {
                let mut file = codex(root)?;
                let mut servers = Table::new();
                servers.set_implicit(true);
                let servers = file.entry(CODEX_SERVERS).or_insert(Item::Table(servers));
                let Some(servers) = servers.as_table_like_mut() else {
                    bail!(
                        "`{CODEX_SERVERS}` in {} is not a table. Fix it, or run setup with \
                         --no-mcp",
                        self.file()
                    );
                };
                let mut server = Table::new();
                server.insert("command", value(SERVER));
                server.insert("args", value(Array::from_iter(["serve"])));
                servers.insert(SERVER, Item::Table(server));
                write(root, self.file(), &file.to_string())?;
                Ok(Some(format!(
                    "Codex reads {} only in a project you have told it to trust",
                    self.file()
                )))
            }
        }
    }
}

fn servers(root: &Path, file: &str) -> anyhow::Result<Map<String, Value>> {
    let path = root.join(file);
    let Some(text) = read_optional(&path).with_context(|| format!("cannot read {file}"))? else {
        return Ok(Map::new());
    };
    match serde_json::from_str(&text) {
        Ok(Value::Object(file)) => Ok(file),
        _ => bail!("{file} is not a JSON object. Fix it, or run setup with --no-mcp"),
    }
}

fn codex(root: &Path) -> anyhow::Result<DocumentMut> {
    let file = Client::Codex.file();
    let text = read_optional(&root.join(file)).with_context(|| format!("cannot read {file}"))?;
    // The parse error is left out, since it quotes a file that may hold secrets.
    text.unwrap_or_default()
        .parse()
        .map_err(|_| anyhow!("{file} is not valid TOML. Fix it, or run setup with --no-mcp"))
}

fn write(root: &Path, file: &str, text: &str) -> anyhow::Result<()> {
    std::fs::write(root.join(file), text).with_context(|| format!("cannot write {file}"))
}

fn add_server(root: &Path, name: &str, server: Value) -> anyhow::Result<()> {
    let mut file = servers(root, name)?;
    let servers = file
        .entry("mcpServers")
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(servers) = servers else {
        bail!("`mcpServers` in {name} is not an object. Fix it, or run setup with --no-mcp");
    };
    servers.insert(SERVER.to_owned(), server);
    let mut text = serde_json::to_string_pretty(&file)?;
    text.push('\n');
    write(root, name, &text)
}

/// Registers through `claude` when it is installed, and otherwise writes the file.
fn register_claude(root: &Path) -> anyhow::Result<Option<String>> {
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
                Ok(output) if output.status.success() && Client::Claude.registered(root)? => {
                    return Ok(None);
                }
                Ok(output) => Some(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
                Err(error) => Some(error.to_string()),
            }
        }
        None => None,
    };
    add_server(
        root,
        FILE,
        json!({"type": "stdio", "command": SERVER, "args": ["serve"]}),
    )?;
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
