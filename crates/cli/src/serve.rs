//! `mcp-docs serve`: the MCP server over stdio, a thin adapter over the operations layer
//! (spec §9). Only protocol messages go to stdout; no tracing subscriber is installed, so
//! `rmcp` cannot write Document contents to a log.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use mcp_docs_core::index::Index;
use mcp_docs_core::index::sqlite::SqliteIndex;
use mcp_docs_core::ops::{
    AppendJournalRequest, BriefRequest, BriefResponse, CreateRequest, Engine, HistoryRequest,
    HistoryResponse, IndexFactory, Markdown, OpsError, ReadRequest, ReadResponse, RemoveRequest,
    RepinRequest, RestoreRequest, ReviseRequest, SearchRequest, SearchResponse,
    SetAdrStatusRequest, Settings, WriteResponse,
};
use rmcp::handler::server::tool::{schema_for_input, schema_for_output};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    JsonObject, ListResourcesResult, ListToolsResult, PaginatedRequestParams,
    ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource,
    ResourceContents, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
};
use rmcp::schemars::JsonSchema;
use rmcp::service::RequestContext;
use rmcp::transport::stdio;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

const INSTRUCTIONS: &str = "\
mcp-docs is this repository's working memory: Docs, ADRs and Journals kept outside git.
Call `brief` first. Before editing a file, `search` with references_path. Record progress with
`append_journal`, and hard-to-reverse decisions as ADRs with `create`. To change a Document,
`read` it and pass its current_revision as base_revision.";
const MARKDOWN: &str = "text/markdown";
const ROOTS_TIMEOUT: Duration = Duration::from_secs(5);

pub async fn run(read_only: bool) -> anyhow::Result<()> {
    let mut settings = Settings::new(std::env::current_dir()?, index_factory());
    settings.read_only = read_only;
    let server = Server {
        engine: Engine::new(settings),
        tools: tools(read_only),
    };
    server.serve(stdio()).await?.waiting().await?;
    Ok(())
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

struct Server {
    engine: Engine,
    tools: Vec<Tool>,
}

fn tool<Request, Response>(name: &'static str, writes: bool, description: &'static str) -> Tool
where
    Request: JsonSchema + 'static,
    Response: JsonSchema + 'static,
{
    let annotations = ToolAnnotations::new().read_only(!writes).open_world(false);
    // Nothing a write does is lost: history keeps it, and removal can be undone.
    let annotations = if writes {
        annotations.destructive(false)
    } else {
        annotations
    };
    // Only a type that is not a JSON object has no input schema, and every request is one.
    let input = schema_for_input::<Request>().unwrap_or_default();
    let mut tool = Tool::new(name, description, input).annotate(annotations);
    tool.output_schema = Some(schema_for_output::<Response>());
    tool
}

fn tools(read_only: bool) -> Vec<Tool> {
    let mut tools = vec![
        tool::<SearchRequest, SearchResponse>(
            "search",
            false,
            "Find Documents and Journal Entries, as compact rows. Superseded ADRs and removed \
             Documents are hidden unless asked for.",
        ),
        tool::<ReadRequest, ReadResponse>(
            "read",
            false,
            "Read one Document: frontmatter, body, and its Repo References with their staleness.",
        ),
        tool::<HistoryRequest, HistoryResponse>(
            "history",
            false,
            "List the changes to a Document, newest first, with who made each and from where.",
        ),
        tool::<BriefRequest, BriefResponse>(
            "brief",
            false,
            "A short summary of the Project's memory. Call it at the start of a session.",
        ),
    ];
    if read_only {
        return tools;
    }
    tools.extend([
        tool::<CreateRequest, WriteResponse>(
            "create",
            true,
            "Create a Doc or an ADR. To replace an ADR, create one that supersedes it.",
        ),
        tool::<ReviseRequest, WriteResponse>(
            "revise",
            true,
            "Change a Doc or a proposed ADR, with a whole new body or targeted edits.",
        ),
        tool::<AppendJournalRequest, WriteResponse>(
            "append_journal",
            true,
            "Add an Entry to the current branch's Journal, or to a topic's. Entries are never \
             edited; correct one by appending another.",
        ),
        tool::<SetAdrStatusRequest, WriteResponse>(
            "set_adr_status",
            true,
            "Accept, reject or deprecate an ADR. An accepted body is frozen.",
        ),
        tool::<RepinRequest, WriteResponse>(
            "repin",
            true,
            "Record that a Document still holds for the files it references as they are now.",
        ),
        tool::<RemoveRequest, WriteResponse>(
            "remove",
            true,
            "Hide a Doc, a proposed ADR or a Journal. `restore` undoes it.",
        ),
        tool::<RestoreRequest, WriteResponse>("restore", true, "Bring back a removed Document."),
    ]);
    tools
}

fn parse<T: DeserializeOwned>(arguments: JsonObject) -> Result<T, OpsError> {
    serde_json::from_value(Value::Object(arguments)).map_err(|error| {
        OpsError::InvalidInput(format!(
            "invalid arguments: {error}. Check the tool's input schema"
        ))
    })
}

fn failure(message: String) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message)])
}

fn reply<T: Serialize + Markdown>(response: &T) -> CallToolResult {
    match serde_json::to_value(response) {
        Ok(value) => {
            let mut result = CallToolResult::success(vec![ContentBlock::text(response.markdown())]);
            result.structured_content = Some(value);
            result
        }
        Err(error) => failure(format!(
            "the result could not be encoded: {error}. This is a bug in mcp-docs; report it"
        )),
    }
}

impl Server {
    /// `None` for a tool that does not exist.
    async fn dispatch(
        &self,
        name: &str,
        arguments: JsonObject,
        roots: &[PathBuf],
    ) -> Result<Option<CallToolResult>, OpsError> {
        let engine = &self.engine;
        Ok(Some(match name {
            "search" => reply(&engine.search(roots, parse(arguments)?).await?),
            "read" => reply(&engine.read(roots, parse(arguments)?).await?),
            "history" => reply(&engine.history(roots, parse(arguments)?).await?),
            "brief" => reply(&engine.brief(roots, parse(arguments)?).await?),
            // The engine refuses these itself when read-only, with a message that says why.
            "create" => reply(&engine.create(roots, parse(arguments)?).await?),
            "revise" => reply(&engine.revise(roots, parse(arguments)?).await?),
            "append_journal" => reply(&engine.append_journal(roots, parse(arguments)?).await?),
            "set_adr_status" => reply(&engine.set_adr_status(roots, parse(arguments)?).await?),
            "repin" => reply(&engine.repin(roots, parse(arguments)?).await?),
            "remove" => reply(&engine.remove(roots, parse(arguments)?).await?),
            "restore" => reply(&engine.restore(roots, parse(arguments)?).await?),
            _ => return Ok(None),
        }))
    }
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_server_info(Implementation::new("mcp-docs", env!("CARGO_PKG_VERSION")))
        .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.tools.clone()))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.tools.iter().find(|tool| tool.name == name).cloned()
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let arguments = request.arguments.unwrap_or_default();
        // A named repository wins over the workspace, so there is no need to ask for it.
        let roots = match arguments.get("repo_path") {
            Some(Value::String(_)) => Vec::new(),
            _ => workspace_roots(&context).await,
        };
        match self.dispatch(&request.name, arguments, &roots).await {
            Ok(Some(result)) => Ok(result.into()),
            Ok(None) => Err(ErrorData::invalid_params(
                format!("there is no tool named {:?}", request.name),
                None,
            )),
            Err(error) => Ok(failure(error.to_string()).into()),
        }
    }

    async fn list_resources(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        // Everything comes in one page, so no cursor was ever issued.
        if request.is_some_and(|params| params.cursor.is_some()) {
            return Err(ErrorData::invalid_params("unknown cursor", None));
        }
        let roots = workspace_roots(&context).await;
        let list = self
            .engine
            .resources(&roots)
            .await
            .map_err(protocol_error)?;
        Ok(ListResourcesResult::with_all_items(
            list.resources
                .into_iter()
                .map(|resource| {
                    Resource::new(resource.uri, resource.name)
                        .with_title(resource.title)
                        .with_mime_type(MARKDOWN)
                })
                .collect(),
        ))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let roots = workspace_roots(&context).await;
        let text = self
            .engine
            .read_resource(&roots, &request.uri)
            .await
            .map_err(protocol_error)?;
        Ok(ReadResourceResult::new(vec![
            ResourceContents::text(text, request.uri).with_mime_type(MARKDOWN),
        ])
        .into())
    }
}

/// Resources have no tool results to carry an error, so it travels as a protocol error.
fn protocol_error(error: OpsError) -> ErrorData {
    let message = error.to_string();
    match error {
        OpsError::NotFound { .. } | OpsError::Removed { .. } => {
            ErrorData::resource_not_found(message, None)
        }
        OpsError::InvalidInput(_) => ErrorData::invalid_params(message, None),
        _ => ErrorData::internal_error(message, None),
    }
}

/// The client's workspace folders, when it offers them. Newer protocol revisions forbid
/// asking, which leaves the server's own directory.
#[expect(
    deprecated,
    reason = "roots is how current clients say where the workspace is"
)]
async fn workspace_roots(context: &RequestContext<RoleServer>) -> Vec<PathBuf> {
    if !context
        .client_capabilities()
        .is_some_and(|capabilities| capabilities.roots.is_some())
    {
        return Vec::new();
    }
    match tokio::time::timeout(ROOTS_TIMEOUT, context.peer.list_roots()).await {
        Ok(Ok(listed)) => listed
            .roots
            .iter()
            .filter_map(|root| file_path(&root.uri))
            .collect(),
        Ok(Err(error)) => {
            eprintln!("mcp-docs: the client would not list its roots: {error}");
            Vec::new()
        }
        Err(_) => {
            eprintln!("mcp-docs: the client did not list its roots in time");
            Vec::new()
        }
    }
}

/// The local path of a `file://` URI.
fn file_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let path = rest.strip_prefix("localhost").unwrap_or(rest);
    if !path.starts_with('/') {
        return None;
    }
    let mut bytes = Vec::with_capacity(path.len());
    let mut rest = path.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        let escaped = match (byte, tail) {
            (b'%', [high, low, ..]) => std::str::from_utf8(&[*high, *low])
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok()),
            _ => None,
        };
        match escaped {
            Some(decoded) => {
                bytes.push(decoded);
                rest = &tail[2..];
            }
            None => {
                bytes.push(byte);
                rest = tail;
            }
        }
    }
    let path = String::from_utf8(bytes).ok()?;
    // In `file:///C:/dir` the slash before the drive letter is URI syntax.
    match path.strip_prefix('/') {
        Some(drive) if cfg!(windows) && drive.chars().nth(1) == Some(':') => Some(drive.into()),
        _ => Some(path.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_uris_become_paths() {
        for (uri, path) in [
            ("file:///home/me/repo", Some("/home/me/repo")),
            ("file://localhost/home/me", Some("/home/me")),
            ("file:///a%20dir/caf%C3%A9", Some("/a dir/café")),
            ("file:///100%/x%zz", Some("/100%/x%zz")),
            ("file://elsewhere/share", None),
            ("https://example.invalid/repo", None),
        ] {
            assert_eq!(file_path(uri), path.map(PathBuf::from), "{uri}");
        }
    }

    #[test]
    fn every_tool_has_object_schemas_and_honest_annotations() {
        let all = tools(false);
        assert_eq!(all.len(), 11);
        for tool in &all {
            for schema in [Some(&tool.input_schema), tool.output_schema.as_ref()] {
                let schema = schema.unwrap();
                assert_eq!(schema["type"], "object", "{}", tool.name);
                assert!(schema.contains_key("properties"), "{}", tool.name);
            }
        }
        let read_only: Vec<_> = tools(true).into_iter().map(|tool| tool.name).collect();
        assert_eq!(read_only, ["search", "read", "history", "brief"]);
    }
}
