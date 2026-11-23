use axum::http::request::Parts;
use cortana_mcp::mcp::BrainServer;
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, ListToolsResult, PaginatedRequestParams,
        ServerConfig, Tool,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};

use crate::auth::Principal;

pub(super) const PATH: &str = "/mcp";

#[derive(Clone)]
pub(super) struct HttpBrain(BrainServer);

pub(super) fn service(brain: BrainServer) -> StreamableHttpService<HttpBrain, LocalSessionManager> {
    // Host validation is shared with the HTTP API and follows live policy reloads.
    let config = StreamableHttpServerConfig::default()
        .disable_allowed_hosts()
        .enforce_origin_validation()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(1024 * 1024);
    StreamableHttpService::new(
        move || Ok(HttpBrain(brain.clone())),
        Default::default(),
        config,
    )
}

impl ServerHandler for HttpBrain {
    fn get_info(&self) -> ServerConfig {
        self.0.get_info()
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.0.get_tool(name)
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        self.0.list_tools(request, context).await
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let principal = context
            .extensions
            .get::<Parts>()
            .and_then(|parts| parts.extensions.get::<Principal>())
            .cloned()
            .ok_or_else(|| ErrorData::internal_error("Missing authenticated principal", None))?;
        self.0
            .clone()
            .with_authorized_http_principal(principal)
            .call_tool(request, context)
            .await
    }
}
