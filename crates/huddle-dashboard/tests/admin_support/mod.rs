//! The admin handler a router test serves the dashboard paths with, built the way the daemon
//! builds it.

use huddle_config::env::Env;
use huddle_config::paths::Paths;
use huddle_dashboard::dashboard::{Dashboard, DashboardInputs};
use huddle_dashboard::quota::{QuotaFetcher, catalog_urls};
use huddle_router::dispatch::Router;
use huddle_router::keycache::sources_for;
use huddle_router::server::Handler;
use std::sync::Arc;

/// The dashboard over the router's live state, as a handler for the router's entry.
pub fn admin_for(
    router: &Arc<Router>,
    mut inputs: DashboardInputs,
    env: &Env,
    paths: &Paths,
) -> Handler {
    let tunnels = router.tunnels();
    inputs.connections = Arc::new(move || tunnels.count());
    let quota = QuotaFetcher::new(
        router.client(),
        {
            let (env, paths) = (env.clone(), paths.clone());
            Arc::new(move |provider| sources_for(provider, &env, &paths))
        },
        catalog_urls(env),
    );
    let providers = {
        let router = Arc::clone(router);
        Arc::new(move || router.providers())
    };
    let dashboard = Arc::new(
        Dashboard::new(router.live(), inputs, providers)
            .with_quota(quota)
            .ending_with(router.connections().phase_signal()),
    );
    dashboard.credit_after_finishes();
    dashboard.handler()
}
