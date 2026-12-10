//! JSON-RPC 2.0 client and server over an owner-only UNIX socket.
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::service::{DeviceService, LoginRequest, ServiceError};

const MAX_REQUEST_LINE: usize = 64 * 1024;

/// JSON-RPC request. Deliberately not `Debug`: login params contain a secret.
#[derive(Deserialize)]
struct RpcRequest {
    jsonrpc: String,
    id: Value,
    method: String,
    #[serde(default)]
    params: Option<Value>,
}

/// JSON-RPC response.
#[derive(Debug, Serialize)]
struct RpcResponse {
    jsonrpc: &'static str,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<RpcErrorBody>,
}

/// JSON-RPC error object.
#[derive(Debug, Serialize)]
struct RpcErrorBody {
    code: i32,
    message: String,
}

/// Handle used to stop RPC server.
#[derive(Debug, Clone)]
pub struct ShutdownHandle {
    stop: Arc<AtomicBool>,
}

impl ShutdownHandle {
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Release);
    }
}

/// Client-side JSON-RPC failure.
///
/// Connection failures are kept distinct from remote RPC errors so desktop
/// clients can show "daemon unreachable" instead of incorrectly treating a
/// stopped daemon as "not logged in".
#[derive(Debug)]
pub enum RpcClientError {
    Connect { path: PathBuf, source: io::Error },
    Encode(serde_json::Error),
    Write(io::Error),
    Flush(io::Error),
    Read(io::Error),
    InvalidResponse(String),
    Remote { code: i32, message: String },
    MissingResult,
}

impl RpcClientError {
    /// True when no daemon could be reached at the configured socket path.
    pub fn is_daemon_unavailable(&self) -> bool {
        matches!(self, Self::Connect { .. })
    }
}

impl std::fmt::Display for RpcClientError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Connect { path, source } => {
                write!(
                    formatter,
                    "daemon unavailable at {}: {source}",
                    path.display()
                )
            }
            Self::Encode(error) => write!(formatter, "encode request: {error}"),
            Self::Write(error) => write!(formatter, "write request: {error}"),
            Self::Flush(error) => write!(formatter, "flush request: {error}"),
            Self::Read(error) => write!(formatter, "read response: {error}"),
            Self::InvalidResponse(message) => {
                write!(formatter, "invalid JSON-RPC response: {message}")
            }
            Self::Remote { code, message } => write!(formatter, "daemon error {code}: {message}"),
            Self::MissingResult => write!(formatter, "JSON-RPC response has no result"),
        }
    }
}

impl std::error::Error for RpcClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Connect { source, .. }
            | Self::Write(source)
            | Self::Flush(source)
            | Self::Read(source) => Some(source),
            Self::Encode(source) => Some(source),
            Self::InvalidResponse(_) | Self::Remote { .. } | Self::MissingResult => None,
        }
    }
}

/// Owner-only JSON-RPC server.
pub struct RpcServer {
    listener: UnixListener,
    service: Arc<dyn DeviceService>,
    stop: Arc<AtomicBool>,
    socket_path: PathBuf,
}

impl RpcServer {
    /// Bind server socket. Parent directory and socket use owner-only modes.
    pub fn bind(path: impl AsRef<Path>, service: Arc<dyn DeviceService>) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
        }
        match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                if !metadata.file_type().is_socket() || metadata.uid() != unsafe { libc::geteuid() }
                {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "existing RPC path is not current-user socket",
                    ));
                }
                if UnixStream::connect(&path).is_ok() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "RPC daemon already running",
                    ));
                }
                fs::remove_file(&path)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let listener = UnixListener::bind(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        let stop = Arc::new(AtomicBool::new(false));
        Ok(Self {
            listener,
            service,
            stop,
            socket_path: path,
        })
    }

    pub fn shutdown_handle(&self) -> ShutdownHandle {
        ShutdownHandle {
            stop: Arc::clone(&self.stop),
        }
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Serve until shutdown handle is triggered.
    pub fn run(self) -> io::Result<()> {
        self.listener.set_nonblocking(true)?;
        while !self.stop.load(Ordering::Acquire) {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false)?;
                    let service = Arc::clone(&self.service);
                    thread::spawn(move || {
                        if let Err(error) = handle_connection(stream, service) {
                            eprintln!("aura-usbd: RPC connection: {error}");
                        }
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(25));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

impl Drop for RpcServer {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket_path);
    }
}

fn handle_connection(stream: UnixStream, service: Arc<dyn DeviceService>) -> io::Result<()> {
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    loop {
        let line = match read_limited_line(&mut reader) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(error) => {
                let response = error_response(Value::Null, -32600, &error.to_string());
                write_response(&mut writer, &response)?;
                break;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<RpcRequest>(&line) {
            Ok(request) => dispatch(request, service.as_ref()),
            Err(error) => error_response(Value::Null, -32700, &format!("parse error: {error}")),
        };
        write_response(&mut writer, &response)?;
    }
    Ok(())
}

fn read_limited_line(reader: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut bytes = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if bytes.is_empty() {
                return Ok(None);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unterminated RPC request line",
            ));
        }
        if let Some(position) = available.iter().position(|byte| *byte == b'\n') {
            let line_length = position + 1;
            if bytes.len() + line_length > MAX_REQUEST_LINE {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "request line exceeds 64 KiB",
                ));
            }
            bytes.extend_from_slice(&available[..line_length]);
            reader.consume(line_length);
            return Ok(Some(String::from_utf8_lossy(&bytes).into_owned()));
        }
        if bytes.len() + available.len() > MAX_REQUEST_LINE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "request line exceeds 64 KiB",
            ));
        }
        let length = available.len();
        bytes.extend_from_slice(available);
        reader.consume(length);
    }
}

fn write_response(writer: &mut UnixStream, response: &RpcResponse) -> io::Result<()> {
    let mut encoded = serde_json::to_vec(response).map_err(io::Error::other)?;
    encoded.push(b'\n');
    writer.write_all(&encoded)?;
    writer.flush()
}

fn dispatch(request: RpcRequest, service: &dyn DeviceService) -> RpcResponse {
    if request.jsonrpc != "2.0" {
        return error_response(request.id, -32600, "jsonrpc must be \"2.0\"");
    }
    let result = match request.method.as_str() {
        "list" => service.list().map(json_value).map_err(service_error),
        "up" => indexed(request.params, |index| service.up(index)),
        "down" => indexed(request.params, |index| service.down(index)),
        "status" => service.status().map(json_value).map_err(service_error),
        "info" => indexed(request.params, |index| service.info(index)),
        "recover" => indexed(request.params, |index| service.recover(index)),
        "auth_status" => service.auth_status().map(json_value).map_err(service_error),
        "logout" => service.logout().map(json_value).map_err(service_error),

        "login" => {
            let params = request.params.unwrap_or(Value::Null);
            match serde_json::from_value::<LoginRequest>(params) {
                Ok(request) => service
                    .login(request)
                    .map(json_value)
                    .map_err(service_error),
                Err(error) => Err(RpcErrorBody {
                    code: -32602,
                    message: error.to_string(),
                }),
            }
        }

        method => {
            return error_response(request.id, -32601, &format!("unknown method {method:?}"));
        }
    };
    match result {
        Ok(value) => RpcResponse {
            jsonrpc: "2.0",
            id: request.id,
            result: Some(value),
            error: None,
        },
        Err(error) => error_response(request.id, error.code, &error.message),
    }
}

fn indexed<T, F>(params: Option<Value>, operation: F) -> Result<Value, RpcErrorBody>
where
    T: serde::Serialize,
    F: FnOnce(usize) -> Result<T, ServiceError>,
{
    let index = parse_index(params)?;
    operation(index).map(json_value).map_err(service_error)
}

fn json_value<T: serde::Serialize>(value: T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

fn parse_index(params: Option<Value>) -> Result<usize, RpcErrorBody> {
    let Some(params) = params else {
        return Ok(0);
    };
    let object = params.as_object().ok_or_else(|| RpcErrorBody {
        code: -32602,
        message: "params must be object".to_string(),
    })?;
    if object.is_empty() {
        return Ok(0);
    }
    let value = object.get("index").ok_or_else(|| RpcErrorBody {
        code: -32602,
        message: "params.index is required".to_string(),
    })?;
    let index = value.as_u64().ok_or_else(|| RpcErrorBody {
        code: -32602,
        message: "params.index must be non-negative integer".to_string(),
    })?;
    usize::try_from(index).map_err(|_| RpcErrorBody {
        code: -32602,
        message: "params.index is out of range".to_string(),
    })
}

fn service_error(error: ServiceError) -> RpcErrorBody {
    let code = match &error {
        ServiceError::NotFound(_) => -32004,
        ServiceError::Invalid(_) => -32602,
        ServiceError::Unavailable(_) => -32003,
        ServiceError::Internal(_) => -32603,
    };
    RpcErrorBody {
        code,
        message: error.to_string(),
    }
}

fn error_response(id: Value, code: i32, message: &str) -> RpcResponse {
    RpcResponse {
        jsonrpc: "2.0",
        id,
        result: None,
        error: Some(RpcErrorBody {
            code,
            message: message.to_string(),
        }),
    }
}

/// Default daemon socket path.
///
/// Runtime IPC belongs in `$XDG_RUNTIME_DIR`, not in cache storage. Fall back
/// to `$XDG_CACHE_HOME` for headless setups without a runtime directory, then
/// to `$HOME/.cache`. Relative XDG base directories are ignored as required by
/// the XDG Base Directory specification.
pub fn default_socket_path() -> io::Result<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    select_socket_path(runtime, cache, home)
}

fn select_socket_path(
    runtime: Option<PathBuf>,
    cache: Option<PathBuf>,
    home: Option<PathBuf>,
) -> io::Result<PathBuf> {
    if let Some(runtime) = runtime {
        return Ok(runtime.join("fbox-usb/aura-usbd.sock"));
    }
    if let Some(cache) = cache {
        return Ok(cache.join("fbox-usb/aura-usbd.sock"));
    }
    let home = home.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
    Ok(home.join(".cache/fbox-usb/aura-usbd.sock"))
}

/// Owner-only JSON-RPC client used by CLI and desktop clients.
#[derive(Debug, Clone)]
pub struct RpcClient {
    socket: PathBuf,
}

impl RpcClient {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
        }
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket
    }

    /// Call one daemon method with an object `params` and return its `result` value.
    pub fn call_params(&self, method: &str, params: Value) -> Result<Value, RpcClientError> {
        self.exchange(request_object_params(1, method, params))
    }

    /// Call one daemon method by device index and return its `result` value.
    pub fn call(&self, method: &str, index: Option<usize>) -> Result<Value, RpcClientError> {
        self.exchange(request_object(1, method, index))
    }

    /// Check that a daemon is listening without sending an RPC request.
    pub fn check_connection(&self) -> Result<(), RpcClientError> {
        UnixStream::connect(&self.socket)
            .map(|_| ())
            .map_err(|source| RpcClientError::Connect {
                path: self.socket.clone(),
                source,
            })
    }

    /// Perform one JSON-RPC round trip and extract the `result` field.
    fn exchange(&self, request: Value) -> Result<Value, RpcClientError> {
        let mut stream =
            UnixStream::connect(&self.socket).map_err(|source| RpcClientError::Connect {
                path: self.socket.clone(),
                source,
            })?;
        let mut encoded = serde_json::to_vec(&request).map_err(RpcClientError::Encode)?;
        encoded.push(b'\n');
        stream.write_all(&encoded).map_err(RpcClientError::Write)?;
        stream.flush().map_err(RpcClientError::Flush)?;

        let mut response = String::new();
        BufReader::new(stream)
            .read_line(&mut response)
            .map_err(RpcClientError::Read)?;
        let value: Value = serde_json::from_str(&response)
            .map_err(|error| RpcClientError::InvalidResponse(error.to_string()))?;
        if let Some(error) = value.get("error") {
            let code = error.get("code").and_then(Value::as_i64).unwrap_or(0) as i32;
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown RPC error");
            return Err(RpcClientError::Remote {
                code,
                message: message.to_string(),
            });
        }
        value
            .get("result")
            .cloned()
            .ok_or(RpcClientError::MissingResult)
    }
}

/// Build one request object for clients and tests.
pub fn request_object(id: u64, method: &str, index: Option<usize>) -> Value {
    match index {
        Some(index) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": { "index": index }
        }),
        None => json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method
        }),
    }
}

/// Build a request object carrying explicit `params` (used by `login`).
pub fn request_object_params(id: u64, method: &str, params: Value) -> Value {
    json!({
     "jsonrpc": "2.0",
     "id": id,
     "method": method,
     "params": params,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::{
        AuthStatus, CredentialSource, DaemonStatus, DeviceInfo, DeviceState, LoginRequest,
    };
    use std::sync::Mutex;

    struct MockService {
        devices: Mutex<Vec<DeviceInfo>>,
    }

    impl MockService {
        fn new() -> Self {
            Self {
                devices: Mutex::new(vec![DeviceInfo {
                    index: 0,
                    state: DeviceState::Closed,
                    busid: Some("1-1".to_string()),
                    vid: Some(0x04a9),
                    pid: Some(0x1904),
                    port: None,
                    speed: Some(3),
                    box_status: None,
                    name: None,
                    manufacturer: None,
                    transferred: false,
                }]),
            }
        }
    }

    impl DeviceService for MockService {
        fn list(&self) -> Result<Vec<DeviceInfo>, ServiceError> {
            Ok(self.devices.lock().expect("devices").clone())
        }

        fn up(&self, index: usize) -> Result<DeviceInfo, ServiceError> {
            let mut devices = self.devices.lock().expect("devices");
            let device = devices
                .get_mut(index)
                .ok_or_else(|| ServiceError::NotFound("device".to_string()))?;
            device.state = DeviceState::Attached;
            Ok(device.clone())
        }

        fn down(&self, index: usize) -> Result<DeviceInfo, ServiceError> {
            let mut devices = self.devices.lock().expect("devices");
            let device = devices
                .get_mut(index)
                .ok_or_else(|| ServiceError::NotFound("device".to_string()))?;
            device.state = DeviceState::Detached;
            Ok(device.clone())
        }

        fn status(&self) -> Result<DaemonStatus, ServiceError> {
            Ok(DaemonStatus {
                healthy: true,
                devices: self.list()?,

                auth: AuthStatus {
                    logged_in: false,
                    user: None,
                    host: None,
                    source: CredentialSource::None,
                    session_active: false,
                },
            })
        }

        fn info(&self, index: usize) -> Result<DeviceInfo, ServiceError> {
            self.devices
                .lock()
                .expect("devices")
                .get(index)
                .cloned()
                .ok_or_else(|| ServiceError::NotFound("device".to_string()))
        }

        fn recover(&self, index: usize) -> Result<DeviceInfo, ServiceError> {
            self.info(index)
        }

        fn login(&self, request: LoginRequest) -> Result<AuthStatus, ServiceError> {
            Ok(AuthStatus {
                logged_in: true,
                user: request.user,
                host: request.host,
                source: CredentialSource::File,
                session_active: false,
            })
        }

        fn logout(&self) -> Result<AuthStatus, ServiceError> {
            Ok(AuthStatus {
                logged_in: false,
                user: None,
                host: None,
                source: CredentialSource::None,
                session_active: false,
            })
        }

        fn auth_status(&self) -> Result<AuthStatus, ServiceError> {
            Ok(AuthStatus {
                logged_in: false,
                user: None,
                host: None,
                source: CredentialSource::None,
                session_active: false,
            })
        }
    }

    #[test]
    fn login_request_debug_redacts_password() {
        let request = LoginRequest {
            user: Some("alice".to_string()),
            password: "s3cret".to_string(),
            host: None,
            save: true,
        };
        let debug = format!("{request:?}");
        assert!(debug.contains("alice"));
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains("s3cret"));
    }

    #[test]
    fn dispatch_maps_methods_and_params() {
        let service = MockService::new();
        let request: RpcRequest =
            serde_json::from_value(request_object(1, "up", Some(0))).expect("request");
        let response = dispatch(request, &service);
        assert_eq!(response.id, json!(1));
        assert_eq!(response.result.expect("result")["state"], json!("attached"));
    }

    #[test]
    fn dispatch_rejects_unknown_method() {
        let service = MockService::new();
        let request: RpcRequest =
            serde_json::from_value(request_object(2, "bogus", None)).expect("request");
        let response = dispatch(request, &service);
        assert_eq!(response.error.expect("error").code, -32601);
    }

    #[test]
    fn dispatch_rejects_invalid_index() {
        let service = MockService::new();
        let value = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "up",
            "params": { "index": -1 }
        });
        let request: RpcRequest = serde_json::from_value(value).expect("request");
        let response = dispatch(request, &service);
        assert_eq!(response.error.expect("error").code, -32602);
    }

    #[test]
    fn oversized_request_line_is_rejected_before_allocation_growth() {
        let mut input = vec![b'x'; MAX_REQUEST_LINE + 1];
        input.push(b'\n');
        let mut reader = std::io::Cursor::new(input);
        let error = read_limited_line(&mut reader).expect_err("too long");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn runtime_socket_path_precedes_cache_and_home() {
        let path = select_socket_path(
            Some(PathBuf::from("/run/user/1000")),
            Some(PathBuf::from("/cache")),
            Some(PathBuf::from("/home/user")),
        )
        .expect("path");
        assert_eq!(
            path,
            PathBuf::from("/run/user/1000/fbox-usb/aura-usbd.sock")
        );
    }

    #[test]
    fn cache_socket_path_precedes_home() {
        let path = select_socket_path(
            None,
            Some(PathBuf::from("/cache")),
            Some(PathBuf::from("/home/user")),
        )
        .expect("path");
        assert_eq!(path, PathBuf::from("/cache/fbox-usb/aura-usbd.sock"));
    }

    #[test]
    fn home_socket_path_is_final_fallback() {
        let path = select_socket_path(None, None, Some(PathBuf::from("/home/user"))).expect("path");
        assert_eq!(
            path,
            PathBuf::from("/home/user/.cache/fbox-usb/aura-usbd.sock")
        );
    }

    #[test]
    fn unavailable_socket_has_typed_error() {
        let path = std::env::temp_dir().join(format!(
            "aura-usbd-missing-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        ));
        let error = RpcClient::new(&path)
            .check_connection()
            .expect_err("daemon unavailable");
        assert!(error.is_daemon_unavailable());
        assert!(error.to_string().contains("daemon unavailable"));
    }

    #[test]
    fn socket_is_owner_only_and_serves_request() {
        let directory = std::env::temp_dir().join(format!(
            "aura-usbd-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).expect("directory");
        let path = directory.join("rpc.sock");
        let server = RpcServer::bind(&path, Arc::new(MockService::new())).expect("bind");
        let shutdown = server.shutdown_handle();
        let handle = thread::spawn(move || server.run());

        let client = RpcClient::new(&path);
        let value = client.call("list", None).expect("list");
        assert_eq!(value[0]["busid"], json!("1-1"));

        let metadata = fs::symlink_metadata(&path).expect("metadata");
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        shutdown.shutdown();
        handle.join().expect("server").expect("run");
        let _ = fs::remove_dir_all(directory);
    }
}
