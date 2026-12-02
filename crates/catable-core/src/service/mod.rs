//! DB Service Engine Manager — DBngin-style local database servers.
//!
//! Catalog of portable engine builds, per-service data dirs, streamed
//! download + extraction with progress, process launch/stop without console
//! windows, readiness probing, state reconciliation and auto-start.

mod catalog;
mod download;
mod launcher;
mod manager;
mod monitor;
mod port;

pub use catalog::{
    DbService, EngineRelease, EngineType, RELEASES, ServiceCatalog, ServiceState, find_release,
    sanitize_db_name,
};
pub use download::{ServiceProgress, find_exe};
pub use launcher::{LaunchResult, StopResult};
pub use manager::{
    EngineVersionInfo, autostart, create_service, engine_versions, get, list, logs, remove,
    restart, start, stop, stop_all, suggest_port, update,
};
pub use monitor::{ProbeResult, ProbeState, is_port_open, probe_detail, probe_service};
pub use port::{find_free_port, port_is_free};
