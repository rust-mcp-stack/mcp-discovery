use async_trait::async_trait;
use rust_mcp_sdk::schema::RpcError;
use rust_mcp_sdk::{mcp_client::ClientHandler, McpClient};

pub struct MyClientHandler;

#[async_trait]
impl ClientHandler for MyClientHandler {
    async fn handle_process_error(
        &self,
        error_message: String,
        runtime: &dyn McpClient,
    ) -> std::result::Result<(), RpcError> {
        if !runtime.is_shut_down().await {
            eprintln!("{error_message}");
        }
        Ok(())
    }
}

pub struct ModernClientHandler;

#[async_trait]
impl rust_mcp_sdk_v2::mcp_client::ClientHandler for ModernClientHandler {
    async fn handle_process_error(
        &self,
        error_message: String,
        runtime: &dyn rust_mcp_sdk_v2::McpClient,
    ) -> std::result::Result<(), rust_mcp_sdk_v2::schema::RpcError> {
        if !runtime.is_shut_down().await {
            eprintln!("{error_message}");
        }
        Ok(())
    }
}
