//! The device-service contract the JSON-RPC layer exposes.
use serde::{Deserialize, Serialize};

/// Public device state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceState {
    Closed,
    Connecting,
    Attached,
    Detached,
    Recovering,
    Failed,
}

/// Device metadata safe to expose over owner-only RPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub index: usize,
    pub state: DeviceState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub busid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vid: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub box_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manufacturer: Option<String>,
    pub transferred: bool,
}

/// Where the active credentials came from (never secret; shown in `status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CredentialSource {
    /// Persisted owner-only credentials file.
    File,
    /// `FBOX_USER`/`FBOX_PASSWORD` process environment (suppressed after logout).
    Environment,
    /// In-memory login not persisted (`--no-save`).
    Memory,
    /// No credentials available.
    None,
}

/// Non-secret summary of the daemon's login state, safe over owner-only RPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthStatus {
    pub logged_in: bool,
    /// User name only; the password is never exposed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Resolved box endpoint (non-secret); `None` when unconfigured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<std::net::SocketAddr>,
    pub source: CredentialSource,
    pub session_active: bool,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginRequest {
    pub user: Option<String>,
    pub password: String,
    #[serde(default)]
    pub host: Option<std::net::SocketAddr>,
    pub save: bool,
}

impl std::fmt::Debug for LoginRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LoginRequest")
            .field("user", &self.user)
            .field("password", &"<redacted>")
            .field("host", &self.host)
            .field("save", &self.save)
            .finish()
    }
}

/// Daemon-wide status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub healthy: bool,
    pub devices: Vec<DeviceInfo>,
    /// Login state; `session_active` derives from the device registry.
    pub auth: AuthStatus,
}

/// Service failure safe to send over RPC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceError {
    NotFound(String),
    Invalid(String),
    Unavailable(String),
    Internal(String),
}

impl ServiceError {
    pub fn message(&self) -> &str {
        match self {
            Self::NotFound(message)
            | Self::Invalid(message)
            | Self::Unavailable(message)
            | Self::Internal(message) => message,
        }
    }
}

impl std::fmt::Display for ServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(message) => write!(f, "not found: {message}"),
            Self::Invalid(message) => write!(f, "invalid request: {message}"),
            Self::Unavailable(message) => write!(f, "unavailable: {message}"),
            Self::Internal(message) => write!(f, "internal error: {message}"),
        }
    }
}

impl std::error::Error for ServiceError {}

/// Device lifecycle operations exposed by daemon.
pub trait DeviceService: Send + Sync + 'static {
    fn list(&self) -> Result<Vec<DeviceInfo>, ServiceError>;
    fn up(&self, index: usize) -> Result<DeviceInfo, ServiceError>;
    fn down(&self, index: usize) -> Result<DeviceInfo, ServiceError>;
    fn status(&self) -> Result<DaemonStatus, ServiceError>;
    fn info(&self, index: usize) -> Result<DeviceInfo, ServiceError>;
    fn recover(&self, index: usize) -> Result<DeviceInfo, ServiceError>;

    /// Authenticate and (optionally) persist credentials; re-establishes the
    /// active source so a later logout cannot reactivate env fallback.
    fn login(&self, request: LoginRequest) -> Result<AuthStatus, ServiceError>;
    fn logout(&self) -> Result<AuthStatus, ServiceError>;
    /// Current login state, never including the password.
    fn auth_status(&self) -> Result<AuthStatus, ServiceError>;
}
