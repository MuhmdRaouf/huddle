//! The route table: the enabled providers and their resolved model ids, built when the lane set
//! is written so a routing decision reads them without allocating.

use std::sync::Arc;

use huddle_catalog::routing::{ResolvedIds, Route, decide_resolved};

use crate::lane::Lane;

/// What a routing decision reads. Built once per lane set; a reload builds a new one.
pub struct RouteTable {
    enabled: Vec<&'static str>,
    resolved: Vec<ResolvedIds>,
}

impl RouteTable {
    pub fn new(enabled: Vec<&'static str>, resolved: Vec<ResolvedIds>) -> RouteTable {
        RouteTable { enabled, resolved }
    }

    /// The table for these lanes: their provider ids and the model ids each answers to.
    pub fn from_lanes(lanes: &[Arc<Lane>]) -> RouteTable {
        RouteTable::new(
            lanes.iter().map(|lane| lane.provider().id).collect(),
            lanes.iter().map(|lane| lane.resolved_ids()).collect(),
        )
    }

    /// The route for `model`: a lane when an enabled provider claims it, else Anthropic.
    pub fn decide(&self, model: &str) -> Route {
        decide_resolved(model, &self.enabled, &self.resolved)
    }
}
