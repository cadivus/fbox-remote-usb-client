//! Daemon: box session, credentials, the live USB/IP service, and the control RPC.
mod credentials;
pub mod live;
pub mod rpc;
pub mod service;

pub use credentials::{
    default_credential_path, load_credentials, save_credentials, CredentialManager,
    CredentialStore, StoredCredentials,
};
pub use live::{AttachMode, LiveConfig, LiveService};
pub use rpc::{
    default_socket_path, request_object, RpcClient, RpcClientError, RpcServer, ShutdownHandle,
};
pub use service::{
    AuthStatus, CredentialSource, DaemonStatus, DeviceInfo, DeviceService, DeviceState,
    LoginRequest, ServiceError,
};
