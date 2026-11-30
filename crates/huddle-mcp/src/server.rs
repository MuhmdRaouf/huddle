use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use huddle_config::env::Env;
use huddle_harness::search_path::{read_login_path, with_search_path};
use rmcp::RoleServer;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    ErrorCode, Implementation, ListResourcesResult, PaginatedRequestParams, ServerCapabilities,
    ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::transport::stdio;
use rmcp::{ErrorData, Json, ServerHandler, ServiceExt, tool, tool_handler, tool_router};

use crate::sources::Sources;
use crate::tools::delegation::{
    self, CancelInput, CancelOutput, Context, ResultInput, ResultOutput, RunInput, RunOutput,
    StatusInput, StatusOutput,
};
use crate::tools::version::{self, VersionInfo};

/// Builds the sources for one tool call, so each call sees the router as it is then.
pub type SourcesFactory = Arc<dyn Fn() -> Box<dyn Sources> + Send + Sync>;

/// The tool registry. Transports hand it a connection and add no tool logic.
#[derive(Clone)]
pub struct HuddleServer {
    version: String,
    sources: SourcesFactory,
    env: Env,
    folder: Option<PathBuf>,
    tool_router: ToolRouter<Self>,
}

impl HuddleServer {
    pub fn new(version: String, sources: SourcesFactory) -> HuddleServer {
        HuddleServer {
            version,
            sources,
            env: Env::with(&[]),
            folder: None,
            tool_router: Self::tool_router()
                + Self::usage_router()
                + Self::providers_router()
                + Self::router_router(),
        }
    }

    /// The environment the delegation tools read their folders and harness settings from. The
    /// login shell is read here, once, and harnesses are searched in its folders first.
    pub fn with_env(mut self, env: Env) -> HuddleServer {
        self.env = with_search_path(&env, read_login_path(&env).as_deref());
        self
    }

    /// The caller's folder, for a transport that has one. Stdio passes its own current folder;
    /// HTTP passes none, so its repo-scoped tools need an explicit `dir`.
    pub fn with_folder(mut self, folder: Option<PathBuf>) -> HuddleServer {
        self.folder = folder;
        self
    }

    /// Runs one blocking delegation tool off the async task, with this server's environment and
    /// binary.
    async fn blocking<T, F>(&self, work: F) -> Result<Json<T>, String>
    where
        T: Send + 'static,
        F: FnOnce(&Context) -> Result<T, String> + Send + 'static,
    {
        let factory = Arc::clone(&self.sources);
        let env = self.env.clone();
        let folder = self.folder.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        // Dropping this future (an MCP cancel, a closed connection) cannot stop the blocking
        // thread; the guard sets the flag the work watches instead.
        let _left = SetOnDrop(Arc::clone(&cancelled));
        tokio::task::spawn_blocking(move || {
            let ctx = Context {
                exe: factory().binary_path(),
                env,
                folder,
                cancelled,
            };
            work(&ctx)
        })
        .await
        .map_err(|err| err.to_string())?
        .map(Json)
    }
}

/// Sets its flag when dropped: the caller of a blocking tool is gone, or the call is done.
struct SetOnDrop(Arc<AtomicBool>);

impl Drop for SetOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl HuddleServer {
    /// Runs `work` on a blocking thread against the sources as they are for this call.
    pub(crate) async fn with_sources<T: Send + 'static>(
        &self,
        work: impl FnOnce(&dyn Sources) -> T + Send + 'static,
    ) -> Result<T, ErrorData> {
        let factory = Arc::clone(&self.sources);
        tokio::task::spawn_blocking(move || work(factory().as_ref()))
            .await
            .map_err(|err| ErrorData::internal_error(err.to_string(), None))
    }
}

#[tool_router]
impl HuddleServer {
    /// The huddle version, whether the router is up, and the binary's path.
    #[tool(name = "huddle_version")]
    async fn huddle_version(&self) -> Result<Json<VersionInfo>, ErrorData> {
        let version = self.version.clone();
        let info = self
            .with_sources(move |sources| version::version(&version, sources))
            .await?;
        Ok(Json(info))
    }

    /// Starts a task on a coding harness in a folder and, unless background is set, waits for
    /// its report. The harness edits files in that folder, so this changes things. Over HTTP `dir` is
    /// required.
    #[tool(name = "huddle_run")]
    async fn huddle_run(
        &self,
        Parameters(input): Parameters<RunInput>,
    ) -> Result<Json<RunOutput>, String> {
        self.blocking(move |ctx| delegation::run(ctx, input)).await
    }

    /// Lists the delegated jobs of the repository in `dir` (required over HTTP), or the live jobs of every repository, with
    /// their state and why they are stuck or failed. Reads only.
    #[tool(name = "huddle_status")]
    async fn huddle_status(
        &self,
        Parameters(input): Parameters<StatusInput>,
    ) -> Result<Json<StatusOutput>, String> {
        self.blocking(move |ctx| delegation::status(ctx, input))
            .await
    }

    /// Reads a job's report, with its diff on request, or decides it: accept commits the change
    /// on the current branch, accept_no_commit leaves it uncommitted, return sends feedback to
    /// the harness. Accepting and returning change things; reading does not. Over HTTP `dir` is
    /// required.
    #[tool(name = "huddle_result")]
    async fn huddle_result(
        &self,
        Parameters(input): Parameters<ResultInput>,
    ) -> Result<Json<ResultOutput>, String> {
        self.blocking(move |ctx| delegation::result(ctx, input))
            .await
    }

    /// Stops a job and marks it cancelled. Its folder stays as it is. This stops a running
    /// harness, so it changes things. Over HTTP `dir` is required.
    #[tool(name = "huddle_cancel")]
    async fn huddle_cancel(
        &self,
        Parameters(input): Parameters<CancelInput>,
    ) -> Result<Json<CancelOutput>, String> {
        self.blocking(move |ctx| delegation::cancel(ctx, input))
            .await
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for HuddleServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("huddle", self.version.clone()))
    }

    /// The server declares tools only, so a resources probe is method-not-found.
    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Err(ErrorData::new(
            ErrorCode::METHOD_NOT_FOUND,
            "this server has tools only, no resources",
            None,
        ))
    }
}

/// Serves `server` as JSON-RPC over stdin and stdout until the client closes stdin.
pub async fn serve_stdio(server: HuddleServer) -> Result<(), String> {
    let running = server.serve(stdio()).await.map_err(|err| err.to_string())?;
    running.waiting().await.map_err(|err| err.to_string())?;
    Ok(())
}
