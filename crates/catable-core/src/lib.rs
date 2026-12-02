//! CATable core — encrypted connection vault, SQL guardrails & driver registry.
//!
//! Design notes (PRD §3.4 & §4):
//! - Profiles live in a local SQLCipher database whose key is sealed with the OS user
//!   account (see `secure_store`); passwords and SSH secrets are encrypted again.
//! - SSH servers are only used once their host key is trusted (see `ssh_hosts`).
//! - Every query (user-authored, AI-generated, or inline edit) passes through
//!   the guardrail engine before reaching a live driver.
//! - The driver registry exposes a capability matrix so the UI can disable
//!   unsupported features per backend instead of failing at runtime.

pub mod ai;
pub mod billing;
mod connection;
pub mod db;
mod driver;
mod error;
mod executor;
mod guard;
pub mod license_local;
pub mod mutation;
mod paths;
pub mod pro;
pub mod schema;
mod secure_store;
pub mod service;
pub mod session;
pub mod sql_builder;
pub mod ssh_hosts;
pub mod tunnel;
pub mod vault;

pub use ai::{
    AiBackendConfig, AiChatRequest, AiChatResponse, AiDbaCopilot, AiExplainRequest,
    AiExplainResponse, SchemaContext,
};
pub use connection::{
    ConnectionConfig, DEFAULT_CONNECT_TIMEOUT_SECS, DriverKind, Environment, SANDBOX_CONNECTION_ID,
    SshAuthType, SshTunnelConfig,
};
pub use driver::DriverRegistry;
pub use error::{CatableError, CatermError, ConnectErrorKind};
pub use executor::{ConnectionTestResult, QueryExecutor, QueryResult, TableInfo};
pub use guard::{GuardVerdict, GuardrailEngine, QueryRisk};
pub use mutation::{
    ApplyResult, CellValue, ColumnChange, ColumnValue, KeyPart, RowChangeSet, RowDelete, RowInsert,
    RowUpdate,
};
pub use schema::{ColumnDetail, ForeignKey, IndexInfo, TableStructure};
pub use session::{BrowseResult, Session, SessionInfo, SessionManager};
pub use sql_builder::{BrowseRequest, Filter, FilterMode, FilterOp, OrderBy};
pub use tunnel::{
    SshTestResult, TunnelSession, open_tunnel, open_tunnel_async, test_ssh_tunnel,
    test_ssh_tunnel_report,
};
pub use vault::{
    MIN_PASSWORD_LEN, PersonalizedGroupInput, PersonalizedGroupRecord, Vault, VaultBackupPayload,
    WorkspaceInput, WorkspaceRecord, change_master_password, is_vault_initialized, reset_vault,
    validate_vault_password,
};
