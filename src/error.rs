use rust_mcp_sdk::error::McpSdkError;
use thiserror::Error;

pub type DiscoveryResult<T> = core::result::Result<T, DiscoveryError>;

#[derive(Debug, Error)]
pub enum DiscoveryError {
    #[error("The MCP Server failed to initialize successfully.")]
    ServerNotInitialized,
    #[error("'{0}' is not a valid template!")]
    InvalidTemplate(String),
    #[error("{0}")]
    InvalidSchema(String),
    #[error("Invalid response from MCP server: {0}")]
    InvalidResponse(String),
    #[error("{0}")]
    ParseTemplate(String),
    #[error("Failed to fetch remote template '{url}': {err}")]
    TemplateFetch { url: String, err: String },
    #[error(
        "Remote template checksum mismatch: expected {expected} but the downloaded content hashed to {actual}."
    )]
    TemplateIntegrity { expected: String, actual: String },
    #[error("Invalid remote template source '{url}': {err}")]
    InvalidRemote { url: String, err: String },
    #[error(
        "Server details are not available. please ensure the discover() method is called first."
    )]
    NotDiscovered,
    #[error("{0}")]
    IoError(#[from] std::io::Error),
    #[error("{0}")]
    McpSdkError(#[from] McpSdkError),
    #[error("{0}")]
    ModernMcpSdkError(#[from] rust_mcp_sdk_v2::error::McpSdkError),
    #[error("Discovery failed using MCP protocol version {protocol}: {error}")]
    ProtocolAttemptFailed { protocol: String, error: String },
    #[error("Could not negotiate a supported MCP protocol version. Attempts: {attempts}")]
    ProtocolNegotiationFailed { attempts: String },
    #[error("{0}")]
    OAuth(#[from] rust_mcp_sdk::auth::ClientError),
    #[error("{0}")]
    SerdeError(#[from] serde_json::Error),
    #[error("{0}")]
    RenderError(#[from] handlebars::RenderError),
    #[error("{0}")]
    RegexError(#[from] regex::Error),
}
