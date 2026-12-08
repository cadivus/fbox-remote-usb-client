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

/// Daemon-wide status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub healthy: bool,
    pub devices: Vec<DeviceInfo>,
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
}
