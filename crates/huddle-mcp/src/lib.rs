//! The MCP tool library: one registry of typed tools that every transport serves.

mod http;
mod machine;
pub mod router_log;
mod server;
mod sources;
mod tools;

pub use http::{HttpService, MCP_BODY_LIMIT, allowed_hosts, allowed_origins, http_service};
pub use machine::{Machine, ProviderSetup};
pub use server::{HuddleServer, SourcesFactory, serve_stdio};
pub use sources::{DiskSources, HistoryPermit, RouterSources, Sources, pick};
pub use tools::version::VersionInfo;
