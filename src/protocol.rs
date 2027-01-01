use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rust_mcp_sdk::schema as legacy_schema;
use rust_mcp_sdk_v2::error::{McpSdkError as ModernSdkError, SdkResult as ModernSdkResult};
use rust_mcp_sdk_v2::mcp_client::{
    client_runtime, ClientRuntime as ModernClientRuntime, McpClientOptions, ToMcpClientHandler,
};
use rust_mcp_sdk_v2::schema as modern_schema;
use rust_mcp_sdk_v2::{
    ClientDetails, McpClient, RequestOptions, StdioTransport, StreamableTransportOptions,
    TransportOptions,
};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::to_value;

use crate::error::{DiscoveryError, DiscoveryResult};
use crate::handler::ModernClientHandler;
use crate::schema::tool_params;
use crate::types::{McpCapabilities, McpServerInfo, McpTaskSupport, McpToolMeta};

pub(crate) const MODERN_PROTOCOL_VERSION: &str = "2026-07-28";
pub(crate) const LEGACY_PROTOCOL_VERSION: &str = "2025-11-25";
const TASKS_EXTENSION: &str = "io.modelcontextprotocol/tasks";
const MAX_LIST_PAGES: usize = 1000;

pub(crate) struct CursorTracker {
    method: &'static str,
    seen: HashSet<String>,
}

impl CursorTracker {
    pub(crate) fn new(method: &'static str) -> Self {
        Self {
            method,
            seen: HashSet::new(),
        }
    }

    pub(crate) fn next(&mut self, cursor: Option<String>) -> DiscoveryResult<Option<String>> {
        let Some(cursor) = cursor else {
            return Ok(None);
        };
        if self.seen.contains(&cursor) {
            return Err(DiscoveryError::InvalidResponse(format!(
                "server repeated a pagination cursor while listing {}",
                self.method
            )));
        }
        if self.seen.len() >= MAX_LIST_PAGES {
            return Err(DiscoveryError::InvalidResponse(format!(
                "server exceeded {MAX_LIST_PAGES} pages while listing {}",
                self.method
            )));
        }
        self.seen.insert(cursor.clone());
        Ok(Some(cursor))
    }
}

pub(crate) enum AttemptError {
    Negotiation(String),
    Fatal(DiscoveryError),
}

pub(crate) struct ConnectionConfig<'a> {
    pub url: Option<&'a str>,
    pub launch_command: &'a [String],
    pub headers: Option<&'a HashMap<String, String>>,
}

pub(crate) async fn discover_modern(
    config: &ConnectionConfig<'_>,
) -> Result<McpServerInfo, AttemptError> {
    let client = match build_modern_client(config) {
        Ok(client) => client,
        Err(err) => return Err(AttemptError::Fatal(err.into())),
    };

    tracing::trace!("Launching MCP server ...");
    if let Err(err) = client.clone().start().await {
        let _ = client.shut_down().await;
        return Err(classify_modern_error(err));
    }
    tracing::trace!("MCP server started successfully.");

    let discover = match client
        .request_discover(modern_schema::RequestParams::default())
        .await
    {
        Ok(result) => result,
        Err(err) => {
            let _ = client.shut_down().await;
            return Err(classify_modern_error(err));
        }
    };

    if !discover
        .supported_versions
        .iter()
        .any(|version| version == MODERN_PROTOCOL_VERSION)
    {
        let _ = client.shut_down().await;
        let supported = if discover.supported_versions.is_empty() {
            "none".to_string()
        } else {
            discover.supported_versions.join(", ")
        };
        return Err(AttemptError::Negotiation(format!(
            "server does not support protocol version {MODERN_PROTOCOL_VERSION}; supported versions: {supported}"
        )));
    }

    let result = collect_modern(&client, &discover).await;
    let _ = client.shut_down().await;
    result.map_err(AttemptError::Fatal)
}

fn build_modern_client(config: &ConnectionConfig<'_>) -> ModernSdkResult<Arc<ModernClientRuntime>> {
    let client_details = modern_client_details();

    match config.url {
        Some(url) => {
            tracing::trace!("connecting to streamable HTTP server at {url}");
            let transport_options = StreamableTransportOptions {
                mcp_url: url.to_string(),
                request_options: RequestOptions {
                    custom_headers: config.headers.cloned(),
                    ..Default::default()
                },
            };
            Ok(client_runtime::with_transport_options(
                client_details,
                transport_options,
                ModernClientHandler,
                None,
            ))
        }
        None => {
            let Some((command, mcp_args)) = config.launch_command.split_first() else {
                return Err(ModernSdkError::Internal {
                    description: "No MCP server command was provided.".to_string(),
                });
            };

            tracing::trace!("launching command : {} {}", command, mcp_args.join(" "));

            let transport = StdioTransport::create_with_server_launch(
                command.clone(),
                mcp_args.to_vec(),
                None,
                TransportOptions::default(),
            )?;

            Ok(client_runtime::create_client(McpClientOptions::new(
                client_details,
                transport,
                ModernClientHandler.to_mcp_client_handler(),
            )))
        }
    }
}

fn empty_json_object() -> modern_schema::JsonObject {
    modern_schema::JsonObject(Default::default())
}

fn modern_client_details() -> ClientDetails {
    ClientDetails {
        client_info: modern_schema::Implementation {
            title: Some("MCP Discovery - By Rust MCP Stack".to_string()),
            name: env!("CARGO_PKG_NAME").to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            description: Some(
                "A lightweight CLI tool built in Rust for discovering and documenting MCP server capabilities."
                    .into(),
            ),
            icons: vec![modern_schema::Icon {
                src: "https://rust-mcp-stack.github.io/mcp-discovery/_media/mcp-discovery.png"
                    .to_string(),
                mime_type: Some("image/png".to_string()),
                sizes: vec!["110x110".to_string()],
                theme: None,
            }],
            website_url: Some("https://rust-mcp-stack.github.io/mcp-discovery".to_string()),
        },
        capabilities: modern_schema::ClientCapabilities {
            elicitation: Some(modern_schema::ClientElicitation {
                form: Some(empty_json_object()),
                url: Some(empty_json_object()),
            }),
            experimental: None,
            extensions: Some(std::collections::BTreeMap::from([(
                TASKS_EXTENSION.to_string(),
                empty_json_object(),
            )])),
            roots: Some(Default::default()),
            sampling: Some(modern_schema::ClientSampling {
                context: Some(empty_json_object()),
                tools: Some(empty_json_object()),
            }),
        },
    }
}

async fn collect_modern(
    client: &Arc<ModernClientRuntime>,
    discover: &modern_schema::DiscoverResult,
) -> DiscoveryResult<McpServerInfo> {
    let server_identity = discover
        .meta
        .as_ref()
        .and_then(|meta| meta.io_modelcontextprotocol_server_info.as_ref());

    let (name, version, title, description, website_url) = match server_identity {
        Some(server) => (
            server.name.clone(),
            server.version.clone(),
            server.title.clone(),
            server.description.clone(),
            server.website_url.clone(),
        ),
        None => (
            "unknown".to_string(),
            "unknown".to_string(),
            None,
            None,
            None,
        ),
    };

    tracing::trace!("Server: {} v{}", name, version);

    let server_capabilities = &discover.capabilities;
    let supports_tasks = server_capabilities
        .extensions
        .as_ref()
        .is_some_and(|extensions| extensions.contains_key(TASKS_EXTENSION));
    let capabilities = McpCapabilities {
        tools: server_capabilities.tools.is_some(),
        prompts: server_capabilities.prompts.is_some(),
        resources: server_capabilities.resources.is_some(),
        logging: server_capabilities.logging.is_some(),
        completions: server_capabilities.completions.is_some(),
        experimental: server_capabilities.experimental.is_some(),
        task: McpTaskSupport {
            tool_call_task: supports_tasks,
            list_task: false,
            cancel_task: supports_tasks,
        },
    };

    tracing::trace!("Capabilities: {}", capabilities);

    let tools = if capabilities.tools {
        tracing::trace!("retrieving tools...");
        let mut tools = list_modern_tools(client)
            .await?
            .into_iter()
            .map(convert_tool)
            .collect::<DiscoveryResult<Vec<_>>>()?;
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        Some(tools)
    } else {
        None
    };

    let prompts: Option<Vec<legacy_schema::Prompt>> = if capabilities.prompts {
        tracing::trace!("retrieving prompts...");
        Some(convert_from_modern(&list_modern_prompts(client).await?)?)
    } else {
        None
    };

    let resources: Option<Vec<legacy_schema::Resource>> = if capabilities.resources {
        tracing::trace!("retrieving resources...");
        Some(convert_from_modern(&list_modern_resources(client).await?)?)
    } else {
        None
    };

    let resource_templates: Option<Vec<legacy_schema::ResourceTemplate>> = if capabilities.resources
    {
        tracing::trace!("retrieving resource templates...");
        match list_modern_resource_templates(client).await {
            Ok(templates) => Some(convert_from_modern(&templates)?),
            Err(err) => {
                tracing::trace!("Unable to retrieve resource templates : {}", err);
                None
            }
        }
    } else {
        None
    };

    Ok(McpServerInfo {
        name,
        version,
        title,
        description,
        website_url,
        capabilities,
        tools,
        prompts,
        resources,
        resource_templates,
    })
}

fn modern_page(cursor: Option<String>) -> modern_schema::PaginatedRequestParams {
    modern_schema::PaginatedRequestParams {
        cursor,
        ..Default::default()
    }
}

async fn list_modern_tools(
    client: &Arc<ModernClientRuntime>,
) -> DiscoveryResult<Vec<modern_schema::Tool>> {
    let mut tracker = CursorTracker::new("tools/list");
    let mut cursor = None;
    let mut tools = Vec::new();
    loop {
        let result = client
            .request_tool_list(Some(modern_page(cursor.take())))
            .await?;
        tools.extend(result.tools);
        match tracker.next(result.next_cursor)? {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok(tools)
}

async fn list_modern_prompts(
    client: &Arc<ModernClientRuntime>,
) -> DiscoveryResult<Vec<modern_schema::Prompt>> {
    let mut tracker = CursorTracker::new("prompts/list");
    let mut cursor = None;
    let mut prompts = Vec::new();
    loop {
        let result = client
            .request_prompt_list(Some(modern_page(cursor.take())))
            .await?;
        prompts.extend(result.prompts);
        match tracker.next(result.next_cursor)? {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok(prompts)
}

async fn list_modern_resources(
    client: &Arc<ModernClientRuntime>,
) -> DiscoveryResult<Vec<modern_schema::Resource>> {
    let mut tracker = CursorTracker::new("resources/list");
    let mut cursor = None;
    let mut resources = Vec::new();
    loop {
        let result = client
            .request_resource_list(Some(modern_page(cursor.take())))
            .await?;
        resources.extend(result.resources);
        match tracker.next(result.next_cursor)? {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok(resources)
}

async fn list_modern_resource_templates(
    client: &Arc<ModernClientRuntime>,
) -> DiscoveryResult<Vec<modern_schema::ResourceTemplate>> {
    let mut tracker = CursorTracker::new("resources/templates/list");
    let mut cursor = None;
    let mut templates = Vec::new();
    loop {
        let result = client
            .request_resource_template_list(Some(modern_page(cursor.take())))
            .await?;
        templates.extend(result.resource_templates);
        match tracker.next(result.next_cursor)? {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok(templates)
}

fn convert_tool(tool: modern_schema::Tool) -> DiscoveryResult<McpToolMeta> {
    let root_schema = to_value(&tool.input_schema)?;
    let input_schema: legacy_schema::ToolInputSchema = serde_json::from_value(root_schema.clone())?;
    let params = tool_params(&input_schema.properties, &root_schema);

    let annotations: Option<legacy_schema::ToolAnnotations> = tool
        .annotations
        .as_ref()
        .map(convert_from_modern)
        .transpose()?;
    let icons: Vec<legacy_schema::Icon> = convert_from_modern(&tool.icons)?;

    Ok(McpToolMeta {
        name: tool.name,
        description: tool.description,
        params,
        input_schema,
        execution: None,
        title: tool.title,
        icons,
        annotations,
        meta: tool.meta.map(|meta| meta.0),
    })
}

fn convert_from_modern<T, S>(value: &S) -> DiscoveryResult<T>
where
    T: DeserializeOwned,
    S: Serialize + ?Sized,
{
    Ok(serde_json::from_value(serde_json::to_value(value)?)?)
}

pub(crate) fn classify_modern_error(err: ModernSdkError) -> AttemptError {
    if is_modern_negotiation_error(&err) {
        AttemptError::Negotiation(err.to_string())
    } else {
        AttemptError::Fatal(err.into())
    }
}

pub(crate) fn classify_legacy_error(err: rust_mcp_sdk::error::McpSdkError) -> AttemptError {
    if is_legacy_negotiation_error(&err) {
        AttemptError::Negotiation(err.to_string())
    } else {
        AttemptError::Fatal(err.into())
    }
}

fn is_modern_negotiation_error(err: &ModernSdkError) -> bool {
    match err {
        ModernSdkError::Protocol { .. } => true,
        ModernSdkError::RpcError(rpc) => is_negotiation_code(rpc.code),
        ModernSdkError::Transport(transport) => match transport {
            rust_mcp_sdk_v2::TransportError::JsonrpcError(rpc) => is_negotiation_code(rpc.code),
            rust_mcp_sdk_v2::TransportError::Http(status) => is_negotiation_status(status.as_u16()),
            _ => false,
        },
        _ => false,
    }
}

fn is_legacy_negotiation_error(err: &rust_mcp_sdk::error::McpSdkError) -> bool {
    match err {
        rust_mcp_sdk::error::McpSdkError::Protocol { .. } => true,
        rust_mcp_sdk::error::McpSdkError::RpcError(rpc) => is_negotiation_code(rpc.code),
        rust_mcp_sdk::error::McpSdkError::Transport(transport) => match transport {
            rust_mcp_sdk::TransportError::JsonrpcError(rpc) => is_negotiation_code(rpc.code),
            rust_mcp_sdk::TransportError::Http(status) => is_negotiation_status(status.as_u16()),
            _ => false,
        },
        _ => false,
    }
}

fn is_negotiation_code(code: i64) -> bool {
    matches!(code, -32022 | -32600 | -32601 | -32602)
}

fn is_negotiation_status(status: u16) -> bool {
    matches!(status, 400 | 405 | 406 | 415)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modern_rpc(code: i64) -> ModernSdkError {
        ModernSdkError::Transport(rust_mcp_sdk_v2::TransportError::JsonrpcError(
            modern_schema::RpcError {
                code,
                data: None,
                message: "rpc error".to_string(),
            },
        ))
    }

    fn legacy_rpc(code: i64) -> rust_mcp_sdk::error::McpSdkError {
        rust_mcp_sdk::error::McpSdkError::Transport(rust_mcp_sdk::TransportError::JsonrpcError(
            legacy_schema::RpcError {
                code,
                data: None,
                message: "rpc error".to_string(),
            },
        ))
    }

    #[test]
    fn modern_unsupported_protocol_is_negotiation_failure() {
        assert!(matches!(
            classify_modern_error(modern_rpc(-32022)),
            AttemptError::Negotiation(_)
        ));
        assert!(matches!(
            classify_modern_error(modern_rpc(-32601)),
            AttemptError::Negotiation(_)
        ));
    }

    #[test]
    fn modern_internal_error_is_fatal() {
        assert!(matches!(
            classify_modern_error(modern_rpc(-32603)),
            AttemptError::Fatal(_)
        ));
    }

    #[test]
    fn modern_protocol_validation_errors_are_fatal() {
        assert!(matches!(
            classify_modern_error(modern_rpc(-32020)),
            AttemptError::Fatal(_)
        ));
        assert!(matches!(
            classify_modern_error(modern_rpc(-32021)),
            AttemptError::Fatal(_)
        ));
    }

    #[test]
    fn legacy_unsupported_protocol_is_negotiation_failure() {
        assert!(matches!(
            classify_legacy_error(legacy_rpc(-32022)),
            AttemptError::Negotiation(_)
        ));
    }

    #[test]
    fn legacy_authentication_and_transport_errors_are_fatal() {
        let auth = rust_mcp_sdk::error::McpSdkError::Internal {
            description: "unauthorized".to_string(),
        };
        assert!(matches!(
            classify_legacy_error(auth),
            AttemptError::Fatal(_)
        ));
    }
}
