//! Daemon: box session, credentials, the live USB/IP service, and the control RPC.
pub mod live;
pub mod rpc;
pub mod service;

pub use live::{AttachMode, LiveConfig, LiveService};
pub use rpc::{default_socket_path, request_object, RpcClient, RpcServer, ShutdownHandle};
pub use service::{DaemonStatus, DeviceInfo, DeviceService, DeviceState, ServiceError};
