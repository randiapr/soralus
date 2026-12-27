#![forbid(unsafe_code)]

use rmcp::ServiceExt;
use rmcp::transport::stdio;
use soralus_mcp::SoralusMcpServer;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let service = SoralusMcpServer::standalone().serve(stdio()).await?;
    service.waiting().await?;
    Ok(())
}
