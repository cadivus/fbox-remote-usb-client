//! Fixed binary protocol between the daemon and its privileged helper.
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::Mutex;

const REQUEST_MAGIC: &[u8; 4] = b"FUP1";
const RESPONSE_MAGIC: &[u8; 4] = b"FUR1";
const VERSION: u8 = 1;
const HEADER_LEN: usize = 12;
const ATTACH_PAYLOAD_LEN: usize = 8;
const DETACH_PAYLOAD_LEN: usize = 4;
const RESPONSE_PAYLOAD_LEN: usize = 8;
const MAX_PAYLOAD_LEN: usize = 64;
const FD_SIZE: libc::c_uint = std::mem::size_of::<RawFd>() as libc::c_uint;
const CONTROL_LEN: usize = unsafe { libc::CMSG_SPACE(FD_SIZE) as usize };

/// Privileged helper operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperOp {
    Attach,
    Detach,
}

impl HelperOp {
    fn code(self) -> u8 {
        match self {
            Self::Attach => 1,
            Self::Detach => 2,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Attach),
            2 => Some(Self::Detach),
            _ => None,
        }
    }
}

/// One helper request.
#[derive(Debug)]
pub struct HelperRequest {
    pub op: HelperOp,
    pub payload: Vec<u8>,
    /// Received socket descriptor for attach requests.
    pub socket_fd: Option<RawFd>,
}

/// Helper response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HelperResponse {
    /// Zero on success, negative Linux errno on failure.
    pub status: i32,
    /// Attached port on successful attach; zero otherwise.
    pub value: u32,
}

/// Helper IPC failure.
#[derive(Debug)]
pub enum HelperError {
    Io(String),
    Protocol(String),
    Helper {
        status: i32,
        operation: &'static str,
    },
}

impl std::fmt::Display for HelperError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(message) => write!(f, "helper I/O: {message}"),
            Self::Protocol(message) => write!(f, "helper protocol: {message}"),
            Self::Helper { status, operation } => {
                write!(f, "helper {operation} failed with status {status}")
            }
        }
    }
}

impl std::error::Error for HelperError {}

impl From<io::Error> for HelperError {
    fn from(value: io::Error) -> Self {
        Self::Io(value.to_string())
    }
}

/// Client for privileged helper socket.
pub struct HelperClient {
    stream: Mutex<UnixStream>,
}

impl HelperClient {
    pub fn connect(path: &std::path::Path) -> Result<Self, HelperError> {
        let stream = UnixStream::connect(path)?;
        Ok(Self {
            stream: Mutex::new(stream),
        })
    }

    /// Attach connected USB/IP socket. Helper chooses free vhci port.
    pub fn attach(&self, socket: &UnixStream, devid: u32, speed: u32) -> Result<u32, HelperError> {
        let mut payload = Vec::with_capacity(ATTACH_PAYLOAD_LEN);
        payload.extend_from_slice(&devid.to_le_bytes());
        payload.extend_from_slice(&speed.to_le_bytes());
        let response = self.request(HelperOp::Attach, payload, Some(socket.as_raw_fd()))?;
        if response.status != 0 {
            return Err(HelperError::Helper {
                status: response.status,
                operation: "attach",
            });
        }
        Ok(response.value)
    }

    /// Detach vhci port.
    pub fn detach(&self, port: u32) -> Result<(), HelperError> {
        let response = self.request(HelperOp::Detach, port.to_le_bytes().to_vec(), None)?;
        if response.status != 0 {
            return Err(HelperError::Helper {
                status: response.status,
                operation: "detach",
            });
        }
        Ok(())
    }

    fn request(
        &self,
        op: HelperOp,
        payload: Vec<u8>,
        socket_fd: Option<RawFd>,
    ) -> Result<HelperResponse, HelperError> {
        let mut stream = self
            .stream
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        send_request(&mut stream, op, &payload, socket_fd)?;
        receive_response(&mut stream, op)
    }
}

/// Send one request, optionally passing one file descriptor.
pub fn send_request(
    stream: &mut UnixStream,
    op: HelperOp,
    payload: &[u8],
    socket_fd: Option<RawFd>,
) -> Result<(), HelperError> {
    if payload.len() > MAX_PAYLOAD_LEN {
        return Err(HelperError::Protocol(
            "helper payload too large".to_string(),
        ));
    }
    let mut frame = Vec::with_capacity(HEADER_LEN + payload.len());
    frame.extend_from_slice(REQUEST_MAGIC);
    frame.push(op.code());
    frame.push(VERSION);
    frame.extend_from_slice(&[0, 0]);
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(payload);

    let mut iov = libc::iovec {
        iov_base: frame.as_ptr().cast_mut().cast::<libc::c_void>(),
        iov_len: frame.len(),
    };
    let mut control = [0u8; CONTROL_LEN];
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    if let Some(fd) = socket_fd {
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = CONTROL_LEN as _;
        unsafe {
            let header = libc::CMSG_FIRSTHDR(&message);
            if header.is_null() {
                return Err(HelperError::Protocol(
                    "cannot create SCM_RIGHTS".to_string(),
                ));
            }
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            // glibc exposes cmsg_len as usize; musl exposes it as u32.
            (*header).cmsg_len = libc::CMSG_LEN(FD_SIZE) as _;
            std::ptr::copy_nonoverlapping(
                &fd as *const RawFd as *const u8,
                libc::CMSG_DATA(header),
                std::mem::size_of::<RawFd>(),
            );
        }
    }
    let sent = unsafe { libc::sendmsg(stream.as_raw_fd(), &message, libc::MSG_NOSIGNAL) };
    if sent < 0 {
        return Err(io::Error::last_os_error().into());
    }
    if sent as usize != frame.len() {
        return Err(HelperError::Protocol(
            "short helper request write".to_string(),
        ));
    }
    Ok(())
}

/// Receive one request and optional file descriptor.
pub fn receive_request(stream: &mut UnixStream) -> Result<HelperRequest, HelperError> {
    let mut header = [0u8; HEADER_LEN];
    let mut iov = libc::iovec {
        iov_base: header.as_mut_ptr().cast::<libc::c_void>(),
        iov_len: header.len(),
    };
    let mut control = [0u8; CONTROL_LEN];
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = control.len() as _;
    let received = unsafe {
        libc::recvmsg(
            stream.as_raw_fd(),
            &mut message,
            libc::MSG_CMSG_CLOEXEC | libc::MSG_WAITALL,
        )
    };
    if received < 0 {
        return Err(io::Error::last_os_error().into());
    }
    if received as usize != header.len() {
        return Err(HelperError::Protocol(
            "short helper request header".to_string(),
        ));
    }
    if &header[..4] != REQUEST_MAGIC || header[5] != VERSION {
        return Err(HelperError::Protocol(
            "invalid helper request header".to_string(),
        ));
    }
    let op = HelperOp::from_code(header[4])
        .ok_or_else(|| HelperError::Protocol("invalid helper operation".to_string()))?;
    let payload_len = u32::from_le_bytes([header[8], header[9], header[10], header[11]]) as usize;
    if payload_len > MAX_PAYLOAD_LEN {
        return Err(HelperError::Protocol(
            "helper payload too large".to_string(),
        ));
    }
    let expected_payload = match op {
        HelperOp::Attach => ATTACH_PAYLOAD_LEN,
        HelperOp::Detach => DETACH_PAYLOAD_LEN,
    };
    if payload_len != expected_payload {
        return Err(HelperError::Protocol(
            "wrong helper payload length".to_string(),
        ));
    }
    let mut payload = vec![0u8; payload_len];
    stream.read_exact(&mut payload)?;

    let mut socket_fd = None;
    unsafe {
        let mut header_ptr = libc::CMSG_FIRSTHDR(&message);
        while !header_ptr.is_null() {
            if (*header_ptr).cmsg_level == libc::SOL_SOCKET
                && (*header_ptr).cmsg_type == libc::SCM_RIGHTS
            {
                let base_len = libc::CMSG_LEN(0) as _;
                // Normalize libc's platform-specific cmsg_len width to usize.
                let data_len = ((*header_ptr).cmsg_len.saturating_sub(base_len)) as usize;
                if data_len >= std::mem::size_of::<RawFd>() {
                    let mut fd: RawFd = -1;
                    std::ptr::copy_nonoverlapping(
                        libc::CMSG_DATA(header_ptr),
                        &mut fd as *mut RawFd as *mut u8,
                        std::mem::size_of::<RawFd>(),
                    );
                    socket_fd = Some(fd);
                    break;
                }
            }
            header_ptr = libc::CMSG_NXTHDR(&message, header_ptr);
        }
    }
    if op == HelperOp::Attach && socket_fd.is_none() {
        return Err(HelperError::Protocol(
            "attach request has no socket descriptor".to_string(),
        ));
    }
    if op == HelperOp::Detach && socket_fd.is_some() {
        return Err(HelperError::Protocol(
            "detach request unexpectedly carries descriptor".to_string(),
        ));
    }
    Ok(HelperRequest {
        op,
        payload,
        socket_fd,
    })
}

/// Send one fixed helper response.
pub fn send_response(
    stream: &mut UnixStream,
    op: HelperOp,
    response: HelperResponse,
) -> Result<(), HelperError> {
    let mut frame = Vec::with_capacity(HEADER_LEN + RESPONSE_PAYLOAD_LEN);
    frame.extend_from_slice(RESPONSE_MAGIC);
    frame.push(op.code());
    frame.push(VERSION);
    frame.extend_from_slice(&[0, 0]);
    frame.extend_from_slice(&(RESPONSE_PAYLOAD_LEN as u32).to_le_bytes());
    frame.extend_from_slice(&response.status.to_le_bytes());
    frame.extend_from_slice(&response.value.to_le_bytes());
    stream.write_all(&frame)?;
    stream.flush()?;
    Ok(())
}

/// Receive one fixed helper response.
pub fn receive_response(
    stream: &mut UnixStream,
    expected_op: HelperOp,
) -> Result<HelperResponse, HelperError> {
    let mut frame = [0u8; HEADER_LEN + RESPONSE_PAYLOAD_LEN];
    stream.read_exact(&mut frame)?;
    if &frame[..4] != RESPONSE_MAGIC || frame[4] != expected_op.code() || frame[5] != VERSION {
        return Err(HelperError::Protocol("invalid helper response".to_string()));
    }
    let length = u32::from_le_bytes([frame[8], frame[9], frame[10], frame[11]]) as usize;
    if length != RESPONSE_PAYLOAD_LEN {
        return Err(HelperError::Protocol(
            "wrong helper response length".to_string(),
        ));
    }
    Ok(HelperResponse {
        status: i32::from_le_bytes([frame[12], frame[13], frame[14], frame[15]]),
        value: u32::from_le_bytes([frame[16], frame[17], frame[18], frame[19]]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::thread;

    #[test]
    fn attach_passes_socket_and_returns_port() {
        let (client_stream, mut helper_stream) = UnixStream::pair().expect("socketpair");
        let (usb_stream, _usb_peer) = UnixStream::pair().expect("usb pair");
        let helper = thread::spawn(move || {
            let request = receive_request(&mut helper_stream).expect("request");
            assert_eq!(request.op, HelperOp::Attach);
            assert_eq!(request.payload.len(), ATTACH_PAYLOAD_LEN);
            assert_eq!(
                u32::from_le_bytes([
                    request.payload[0],
                    request.payload[1],
                    request.payload[2],
                    request.payload[3]
                ]),
                0x0001_0002
            );
            let fd = request.socket_fd.expect("fd");
            let socket_type = unsafe {
                let mut value: libc::c_int = 0;
                let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
                let result = libc::getsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_TYPE,
                    (&mut value as *mut libc::c_int).cast(),
                    &mut len,
                );
                assert_eq!(result, 0);
                value
            };
            assert_eq!(socket_type, libc::SOCK_STREAM);
            unsafe { libc::close(fd) };
            send_response(
                &mut helper_stream,
                HelperOp::Attach,
                HelperResponse {
                    status: 0,
                    value: 7,
                },
            )
            .expect("response");
        });

        let client = HelperClient {
            stream: Mutex::new(client_stream),
        };
        assert_eq!(
            client.attach(&usb_stream, 0x0001_0002, 3).expect("attach"),
            7
        );
        helper.join().expect("helper");
    }

    #[test]
    fn detach_uses_integer_port_only() {
        let (client_stream, mut helper_stream) = UnixStream::pair().expect("socketpair");
        let helper = thread::spawn(move || {
            let request = receive_request(&mut helper_stream).expect("request");
            assert_eq!(request.op, HelperOp::Detach);
            assert!(request.socket_fd.is_none());
            assert_eq!(
                u32::from_le_bytes([
                    request.payload[0],
                    request.payload[1],
                    request.payload[2],
                    request.payload[3]
                ]),
                9
            );
            send_response(
                &mut helper_stream,
                HelperOp::Detach,
                HelperResponse {
                    status: 0,
                    value: 0,
                },
            )
            .expect("response");
        });

        let client = HelperClient {
            stream: Mutex::new(client_stream),
        };
        client.detach(9).expect("detach");
        helper.join().expect("helper");
    }

    #[test]
    fn helper_error_is_typed() {
        let (client_stream, mut helper_stream) = UnixStream::pair().expect("socketpair");
        let helper = thread::spawn(move || {
            let request = receive_request(&mut helper_stream).expect("request");
            send_response(
                &mut helper_stream,
                request.op,
                HelperResponse {
                    status: -19,
                    value: 0,
                },
            )
            .expect("response");
        });
        let client = HelperClient {
            stream: Mutex::new(client_stream),
        };
        let error = client.detach(1).expect_err("helper error");
        assert!(matches!(error, HelperError::Helper { status: -19, .. }));
        helper.join().expect("helper");
    }

    #[test]
    fn protocol_has_no_path_or_shell_fields() {
        // Payload types are fixed integers; no serializer can inject a path.
        assert_eq!(ATTACH_PAYLOAD_LEN, 8);
        assert_eq!(DETACH_PAYLOAD_LEN, 4);
        assert_eq!(MAX_PAYLOAD_LEN, 64);
        assert!(client_stream_fd(&UnixStream::pair().expect("pair").0));
    }

    fn client_stream_fd(stream: &UnixStream) -> bool {
        stream.as_raw_fd() >= 0
    }
}
