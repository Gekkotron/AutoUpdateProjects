//! MCP endpoint (`/mcp`): stateless Streamable HTTP with JSON responses.
//! Tool outputs are the same JSON as the REST bodies.

use std::sync::Arc;

use rmcp::{
    ErrorData, ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig},
    schemars, tool, tool_handler, tool_router,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
    },
};
use serde::Deserialize;

use crate::api::{job_view, project_views};
use crate::app::AppState;
use crate::projects::ProjectError;

const INSTRUCTIONS: &str = "Update self-hosted projects on the GEEKOM: list_projects → update_project → poll get_job until a terminal state.";

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct UpdateProjectInput {
    /// Project name from list_projects
    pub project: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetJobInput {
    /// Job id returned by update_project
    pub job_id: String,
    /// Log lines to return (default 100, max 2000)
    pub tail_lines: Option<u32>,
}

#[derive(Clone)]
pub struct UpdaterMcp {
    state: AppState,
    #[expect(dead_code, reason = "read by the tool_handler macro")]
    tool_router: ToolRouter<Self>,
}

impl UpdaterMcp {
    pub fn new(state: AppState) -> Self {
        Self {
            state,
            tool_router: Self::tool_router(),
        }
    }
}

fn json_result<T: serde::Serialize>(value: &T) -> Result<CallToolResult, ErrorData> {
    let text = serde_json::to_string(value)
        .map_err(|e| ErrorData::internal_error(format!("serialization failed: {e}"), None))?;
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

fn tool_error(message: String) -> Result<CallToolResult, ErrorData> {
    Ok(CallToolResult::error(vec![ContentBlock::text(message)]))
}

#[tool_router]
impl UpdaterMcp {
    #[tool(
        description = "List projects on the GEEKOM with their GitHub repo, current git HEAD and last update. Use `repo` to map merged PRs to project names; `upstream.behind` is the number of commits the checkout is behind its upstream branch and `upstream.ahead` the number of local commits not on it, refreshed about every 15 minutes. `auto_update` says when the service updates the project by itself."
    )]
    async fn list_projects(&self) -> Result<CallToolResult, ErrorData> {
        let state = self.state.clone();
        let views = tokio::task::spawn_blocking(move || project_views(&state))
            .await
            .map_err(|e| ErrorData::internal_error(format!("list failed: {e}"), None))?;
        json_result(&views)
    }

    #[tool(
        description = "Start the project's update script. Returns immediately with a job; poll get_job until state is succeeded, failed or timed_out."
    )]
    async fn update_project(
        &self,
        Parameters(UpdateProjectInput { project }): Parameters<UpdateProjectInput>,
    ) -> Result<CallToolResult, ErrorData> {
        match self.state.runner.enqueue(&project) {
            Ok(job) => json_result(&job),
            Err(ProjectError::NotFound) => tool_error(format!("unknown project: {project}")),
            Err(e) => tool_error(e.to_string()),
        }
    }

    #[tool(
        description = "Get a job's state and the tail of its log. Poll until state is succeeded, failed or timed_out."
    )]
    async fn get_job(
        &self,
        Parameters(GetJobInput { job_id, tail_lines }): Parameters<GetJobInput>,
    ) -> Result<CallToolResult, ErrorData> {
        match job_view(&self.state, &job_id, tail_lines.map(|n| n as usize)) {
            Some(view) => json_result(&view),
            None => tool_error(format!("unknown job: {job_id}")),
        }
    }
}

#[tool_handler]
impl ServerHandler for UpdaterMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "geekom-updater",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(INSTRUCTIONS)
    }
}

/// The `/mcp` service: stateless, JSON responses. Bearer auth is applied by the router.
pub fn service(state: AppState) -> StreamableHttpService<UpdaterMcp, NeverSessionManager> {
    // Host validation is disabled: the service is reached by its LAN address, and
    // every request is already bearer-authenticated.
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .disable_allowed_hosts();
    StreamableHttpService::new(
        move || Ok(UpdaterMcp::new(state.clone())),
        Arc::new(NeverSessionManager::default()),
        config,
    )
}
