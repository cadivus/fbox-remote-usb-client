//! Owner-only privileged helper: host vhci_hcd attach, detach, and status.
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use host_export::helper_protocol::{receive_request, send_response, HelperOp, HelperResponse};
use host_export::linux_backend::{
    attach_node, detach_node, first_free_port, status_node, DEFAULT_HCD_INDEX,
};
use host_export::vhci::{AttachLine, UsbSpeed};

const SOCKET_NAME: &str = "fbox-usb-priv.sock";

fn main() {
    if let Err(error) = run() {
        eprintln!("fbox-usb-priv: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let (socket_path, caller_uid) = parse_args()?;
    validate_socket_path(&socket_path, caller_uid)?;
    if unsafe { libc::geteuid() } != 0 {
        return Err("helper must run with effective root privileges".to_string());
    }
    let listener = create_listener(&socket_path, caller_uid)?;
    let _guard = SocketGuard {
        path: socket_path.clone(),
    };
    println!("ready {}", socket_path.display());
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => handle_connection(stream, caller_uid),
            Err(error) => eprintln!("fbox-usb-priv: accept: {error}"),
        }
    }
    Ok(())
}

fn parse_args() -> Result<(PathBuf, u32), String> {
    let mut args = std::env::args_os().skip(1);
    let mode = args.next().ok_or_else(|| "missing --serve".to_string())?;
    if mode != "--serve" {
        return Err("usage: fbox-usb-priv --serve --socket PATH".to_string());
    }
    let socket_flag = args.next().ok_or_else(|| "missing --socket".to_string())?;
    if socket_flag != "--socket" {
        return Err("usage: fbox-usb-priv --serve --socket PATH".to_string());
    }
    let socket = args
        .next()
        .ok_or_else(|| "missing socket path".to_string())?;
    if args.next().is_some() {
        return Err("unexpected helper argument".to_string());
    }
    let path = PathBuf::from(socket);
    let uid = std::env::var("PKEXEC_UID")
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or_else(|| unsafe { libc::getuid() });
    Ok((path, uid))
}

fn validate_socket_path(path: &Path, caller_uid: u32) -> Result<(), String> {
    let expected_dir = PathBuf::from(format!("/run/user/{caller_uid}"));
    if path.file_name().and_then(|name| name.to_str()) != Some(SOCKET_NAME)
        || path.parent() != Some(expected_dir.as_path())
    {
        return Err(format!(
            "socket must be {}/{}",
            expected_dir.display(),
            SOCKET_NAME
        ));
    }
    Ok(())
}

fn create_listener(path: &Path, caller_uid: u32) -> Result<UnixListener, String> {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if !metadata.file_type().is_socket() || metadata.uid() != caller_uid {
            return Err("existing helper path is not caller-owned socket".to_string());
        }
        if UnixStream::connect(path).is_ok() {
            return Err("privileged helper already running".to_string());
        }
        fs::remove_file(path).map_err(|error| format!("remove stale socket: {error}"))?;
    }
    let listener =
        UnixListener::bind(path).map_err(|error| format!("bind helper socket: {error}"))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("set helper socket mode: {error}"))?;
    let path_c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| "helper socket path contains NUL".to_string())?;
    let result = unsafe { libc::chown(path_c.as_ptr(), caller_uid, u32::MAX) };
    if result != 0 {
        let error = io::Error::last_os_error();
        drop(listener);
        let _ = fs::remove_file(path);
        return Err(format!("chown helper socket: {error}"));
    }
    Ok(listener)
}

fn handle_connection(mut stream: UnixStream, caller_uid: u32) {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(2)));
    if let Err(error) = verify_peer(&stream, caller_uid) {
        eprintln!("fbox-usb-priv: peer rejected: {error}");
        return;
    }
    let request = match receive_request(&mut stream) {
        Ok(request) => request,
        Err(error) => {
            eprintln!("fbox-usb-priv: request rejected: {error}");
            return;
        }
    };
    let response = match request.op {
        HelperOp::Attach => handle_attach(&mut stream, &request),
        HelperOp::Detach => handle_detach(&mut stream, &request),
    };
    if let Err(error) = send_response(&mut stream, request.op, response) {
        eprintln!("fbox-usb-priv: response failed: {error}");
    }
}

fn verify_peer(stream: &UnixStream, caller_uid: u32) -> Result<(), String> {
    let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut length,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    if credentials.uid != caller_uid {
        return Err("peer UID does not match caller".to_string());
    }
    Ok(())
}

fn handle_attach(_stream: &mut UnixStream, request: &host_export::HelperRequest) -> HelperResponse {
    let Some(fd) = request.socket_fd else {
        return HelperResponse {
            status: -libc::EINVAL,
            value: 0,
        };
    };
    let result = attach_received_socket(fd, &request.payload);
    unsafe { libc::close(fd) };
    match result {
        Ok(port) => HelperResponse {
            status: 0,
            value: port,
        },
        Err(status) => HelperResponse { status, value: 0 },
    }
}

fn attach_received_socket(fd: RawFd, payload: &[u8]) -> Result<u32, i32> {
    if payload.len() != 8 || !is_connected_unix_socket(fd) {
        return Err(-libc::EINVAL);
    }
    let devid = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
    let speed_value = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
    let Some(speed) = UsbSpeed::from_u32(speed_value) else {
        return Err(-libc::EINVAL);
    };

    // Port selection can race another attach. Re-read status and retry on
    // EBUSY; every attempt still uses fixed kernel path and integer fields.
    for _ in 0..8 {
        let status =
            fs::read_to_string(status_node(DEFAULT_HCD_INDEX)).map_err(|_| -libc::ENOENT)?;
        let Some(port) = first_free_port(&status, speed) else {
            return Err(-libc::ENODEV);
        };
        let line = AttachLine::new(port, fd, devid, speed).to_line();
        match fs::write(attach_node(DEFAULT_HCD_INDEX), line.as_bytes()) {
            Ok(()) => return Ok(port),
            Err(error) if error.raw_os_error() == Some(libc::EBUSY) => continue,
            Err(error) => {
                eprintln!("fbox-usb-priv: attach sysfs: {error}");
                return Err(-libc::EIO);
            }
        }
    }
    Err(-libc::EBUSY)
}

fn handle_detach(_stream: &mut UnixStream, request: &host_export::HelperRequest) -> HelperResponse {
    if request.payload.len() != 4 {
        return HelperResponse {
            status: -libc::EINVAL,
            value: 0,
        };
    }
    let port = u32::from_le_bytes([
        request.payload[0],
        request.payload[1],
        request.payload[2],
        request.payload[3],
    ]);
    if port > 1023 {
        return HelperResponse {
            status: -libc::EINVAL,
            value: 0,
        };
    }
    match fs::write(detach_node(DEFAULT_HCD_INDEX), port.to_string().as_bytes()) {
        Ok(()) => HelperResponse {
            status: 0,
            value: 0,
        },
        Err(error) => {
            eprintln!("fbox-usb-priv: detach sysfs: {error}");
            HelperResponse {
                status: -libc::EIO,
                value: 0,
            }
        }
    }
}

fn is_connected_unix_socket(fd: RawFd) -> bool {
    let mut socket_type: libc::c_int = 0;
    let mut domain: libc::c_int = 0;
    let mut length = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    let type_result = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&mut socket_type as *mut libc::c_int).cast(),
            &mut length,
        )
    };
    length = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    let domain_result = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_DOMAIN,
            (&mut domain as *mut libc::c_int).cast(),
            &mut length,
        )
    };
    if type_result != 0
        || domain_result != 0
        || socket_type != libc::SOCK_STREAM
        || domain != libc::AF_UNIX
    {
        return false;
    }
    let mut address = [0u8; 128];
    let mut address_length = address.len() as libc::socklen_t;
    let peer_result =
        unsafe { libc::getpeername(fd, address.as_mut_ptr().cast(), &mut address_length) };
    peer_result == 0 && address_length > 0
}

struct SocketGuard {
    path: PathBuf,
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
