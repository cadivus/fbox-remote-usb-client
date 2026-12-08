//! The control session: a request/transfer interface and its operations.
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::framing::{self, op, Reply, MAX_XFER};
#[derive(Debug)]
pub enum AuraError {
    /// Socket read/write failed.
    Io(String),
    /// Peer closed the data channel.
    Closed,
    /// No matching reply arrived before timeout.
    Timeout { corr: u16 },
    /// Malformed frame or invalid caller request.
    Protocol(String),
}

impl std::fmt::Display for AuraError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(message) => write!(f, "AURA I/O: {message}"),
            Self::Closed => write!(f, "AURA session closed"),
            Self::Timeout { corr } => write!(f, "AURA timeout for correlation {corr}"),
            Self::Protocol(message) => write!(f, "AURA protocol: {message}"),
        }
    }
}

impl std::error::Error for AuraError {}

impl From<io::Error> for AuraError {
    fn from(value: io::Error) -> Self {
        Self::Io(value.to_string())
    }
}

type ReplySender = mpsc::SyncSender<Result<Reply, AuraError>>;

struct DispatchState {
    next_corr: u16,
    pending: HashMap<u16, ReplySender>,
    claim_waiter: Option<ReplySender>,
}

struct Inner {
    writer: Mutex<TcpStream>,
    state: Mutex<DispatchState>,
    closed: AtomicBool,
}
pub struct AuraSocket {
    inner: Arc<Inner>,
}

impl AuraSocket {
    pub fn connect(address: SocketAddr, timeout: Duration) -> Result<Self, AuraError> {
        let stream = TcpStream::connect_timeout(&address, timeout)?;
        Self::from_stream(stream)
    }

    /// Build a session over an already-connected stream.
    pub fn from_stream(stream: TcpStream) -> Result<Self, AuraError> {
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        let reader_stream = stream.try_clone()?;
        let inner = Arc::new(Inner {
            writer: Mutex::new(stream),
            state: Mutex::new(DispatchState {
                next_corr: 0,
                pending: HashMap::new(),
                claim_waiter: None,
            }),
            closed: AtomicBool::new(false),
        });
        let reader_inner = Arc::clone(&inner);
        thread::spawn(move || read_loop(reader_stream, reader_inner));
        Ok(Self { inner })
    }
    pub fn claim(&self, timeout: Duration) -> Result<Option<Reply>, AuraError> {
        if self.inner.closed.load(Ordering::Acquire) {
            return Err(AuraError::Closed);
        }
        let (sender, receiver) = mpsc::sync_channel(1);
        {
            let mut state = self.lock_state();
            if state.claim_waiter.is_some() {
                return Err(AuraError::Protocol("claim already in progress".to_string()));
            }
            state.claim_waiter = Some(sender);
        }

        if let Err(error) = self.write_frame(&framing::claim_frame()) {
            self.remove_claim_waiter();
            return Err(error);
        }
        match receiver.recv_timeout(timeout) {
            Ok(result) => result.map(Some),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.remove_claim_waiter();
                Ok(None)
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.remove_claim_waiter();
                Err(AuraError::Closed)
            }
        }
    }

    /// Issue one control-IN transfer.
    pub fn control(
        &self,
        bm: u8,
        request: u8,
        w_value: u16,
        w_index: u16,
        w_length: u16,
        timeout: Duration,
    ) -> Result<Reply, AuraError> {
        let corr = self.allocate_corr()?;
        let frame = framing::control_frame(corr, bm, request, w_value, w_index, w_length, &[]);
        self.request(frame, corr, timeout)
    }

    /// Issue one control-OUT transfer with data stage.
    pub fn control_out(
        &self,
        bm: u8,
        request: u8,
        w_value: u16,
        w_index: u16,
        data: &[u8],
        timeout: Duration,
    ) -> Result<Reply, AuraError> {
        if data.len() > u16::MAX as usize {
            return Err(AuraError::Protocol(
                "control OUT data too large".to_string(),
            ));
        }
        let corr = self.allocate_corr()?;
        let frame =
            framing::control_frame(corr, bm, request, w_value, w_index, data.len() as u16, data);
        self.request(frame, corr, timeout)
    }

    /// Issue one bulk-IN transfer. Box caps one request at [`MAX_XFER`].
    pub fn bulk_in(
        &self,
        endpoint: u8,
        length: usize,
        timeout: Duration,
    ) -> Result<Reply, AuraError> {
        if length > MAX_XFER {
            return Err(AuraError::Protocol(format!(
                "bulk IN length {length} exceeds {MAX_XFER}"
            )));
        }
        let corr = self.allocate_corr()?;
        let frame = framing::bulk_in_frame(corr, endpoint, length as u32);
        self.request(frame.to_vec(), corr, timeout)
    }

    /// Issue one bulk-OUT transfer. Box caps one request at [`MAX_XFER`].
    pub fn bulk_out(
        &self,
        endpoint: u8,
        data: &[u8],
        timeout: Duration,
    ) -> Result<Reply, AuraError> {
        if data.len() > MAX_XFER {
            return Err(AuraError::Protocol(format!(
                "bulk OUT length {} exceeds {MAX_XFER}",
                data.len()
            )));
        }
        let corr = self.allocate_corr()?;
        let frame = framing::bulk_out_frame(corr, endpoint, data);
        self.request(frame, corr, timeout)
    }
    pub fn set_config(&self, configuration: u8, timeout: Duration) -> Result<Reply, AuraError> {
        let corr = self.allocate_corr()?;
        let frame = framing::set_config_frame(corr, configuration);
        self.request(frame.to_vec(), corr, timeout)
    }
    pub fn device_start(&self, timeout: Duration) -> Result<Reply, AuraError> {
        let corr = self.allocate_corr()?;
        let frame = framing::start_frame(corr);
        self.request(frame.to_vec(), corr, timeout)
    }

    /// Select alternate USB interface setting.
    pub fn set_interface(
        &self,
        interface: u8,
        alternate: u8,
        timeout: Duration,
    ) -> Result<Reply, AuraError> {
        let corr = self.allocate_corr()?;
        let frame = framing::set_interface_frame(corr, interface, alternate);
        self.request(frame.to_vec(), corr, timeout)
    }

    /// Number of transfers waiting for a reply.
    pub fn pending_count(&self) -> usize {
        self.lock_state().pending.len()
    }
    pub fn close(&self) {
        self.inner.closed.store(true, Ordering::Release);
        let stream = self.lock_writer();
        let _ = stream.shutdown(std::net::Shutdown::Both);
        self.fail_pending(AuraError::Closed);
    }

    fn request(&self, frame: Vec<u8>, corr: u16, timeout: Duration) -> Result<Reply, AuraError> {
        if self.inner.closed.load(Ordering::Acquire) {
            return Err(AuraError::Closed);
        }
        let (sender, receiver) = mpsc::sync_channel(1);
        {
            let mut state = self.lock_state();
            if state.pending.contains_key(&corr) {
                return Err(AuraError::Protocol(format!(
                    "correlation ID {corr} already pending"
                )));
            }
            state.pending.insert(corr, sender);
        }
        if let Err(error) = self.write_frame(&frame) {
            self.lock_state().pending.remove(&corr);
            return Err(error);
        }
        match receiver.recv_timeout(timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.lock_state().pending.remove(&corr);
                Err(AuraError::Timeout { corr })
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.lock_state().pending.remove(&corr);
                Err(AuraError::Closed)
            }
        }
    }

    fn allocate_corr(&self) -> Result<u16, AuraError> {
        let mut state = self.lock_state();
        loop {
            state.next_corr = state.next_corr.wrapping_add(1);
            if state.next_corr == 0 {
                state.next_corr = 1;
            }
            if !state.pending.contains_key(&state.next_corr) {
                return Ok(state.next_corr);
            }
        }
    }

    fn write_frame(&self, frame: &[u8]) -> Result<(), AuraError> {
        let mut writer = self.lock_writer();
        writer.write_all(frame)?;
        writer.flush()?;
        Ok(())
    }

    fn remove_claim_waiter(&self) {
        self.lock_state().claim_waiter = None;
    }

    fn fail_pending(&self, error: AuraError) {
        let (pending, claim) = {
            let mut state = self.lock_state();
            (
                std::mem::take(&mut state.pending),
                state.claim_waiter.take(),
            )
        };
        for (_, sender) in pending {
            let _ = sender.send(Err(AuraError::Closed));
        }
        if let Some(sender) = claim {
            let _ = sender.send(Err(error));
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, DispatchState> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn lock_writer(&self) -> std::sync::MutexGuard<'_, TcpStream> {
        self.inner
            .writer
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }
}

impl Drop for AuraSocket {
    fn drop(&mut self) {
        self.inner.closed.store(true, Ordering::Release);
        let stream = self.lock_writer();
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }
}

fn read_loop(mut stream: TcpStream, inner: Arc<Inner>) {
    loop {
        let mut length_bytes = [0u8; 2];
        if stream.read_exact(&mut length_bytes).is_err() {
            break;
        }
        let total = u16::from_le_bytes(length_bytes) as usize;
        if total < 8 {
            fail_inner(
                &inner,
                AuraError::Protocol(format!("short frame length {total}")),
            );
            return;
        }
        let mut rest = vec![0u8; total - 2];
        if stream.read_exact(&mut rest).is_err() {
            break;
        }
        let reply = Reply {
            opcode: u16::from_le_bytes([rest[0], rest[1]]),
            corr: u16::from_le_bytes([rest[2], rest[3]]),
            status: u16::from_le_bytes([rest[4], rest[5]]),
            payload: if total > 9 {
                rest[7..].to_vec()
            } else {
                Vec::new()
            },
        };
        route_reply(&inner, reply);
    }
    fail_inner(&inner, AuraError::Closed);
}

fn route_reply(inner: &Inner, reply: Reply) {
    let sender = {
        let mut state = inner
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if reply.opcode == (op::CLAIM | 0x8000) {
            state.claim_waiter.take()
        } else {
            state.pending.remove(&reply.corr)
        }
    };
    if let Some(sender) = sender {
        let _ = sender.send(Ok(reply));
    }
}

fn fail_inner(inner: &Inner, error: AuraError) {
    inner.closed.store(true, Ordering::Release);
    let (pending, claim) = {
        let mut state = inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (
            std::mem::take(&mut state.pending),
            state.claim_waiter.take(),
        )
    };
    for (_, sender) in pending {
        let _ = sender.send(Err(AuraError::Closed));
    }
    if let Some(sender) = claim {
        let _ = sender.send(Err(error));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::MockBox;
    use std::net::TcpListener;

    fn read_frame(stream: &mut TcpStream) -> Vec<u8> {
        let mut length = [0u8; 2];
        stream.read_exact(&mut length).expect("frame length");
        let total = u16::from_le_bytes(length) as usize;
        let mut frame = length.to_vec();
        frame.resize(total, 0);
        stream.read_exact(&mut frame[2..]).expect("frame body");
        frame
    }

    fn reply(corr: u16, status: u16, payload: &[u8]) -> Vec<u8> {
        let total = 9 + payload.len();
        let mut frame = Vec::with_capacity(total);
        frame.extend_from_slice(&(total as u16).to_le_bytes());
        frame.extend_from_slice(&(op::CONTROL | 0x8000).to_le_bytes());
        frame.extend_from_slice(&corr.to_le_bytes());
        frame.extend_from_slice(&status.to_le_bytes());
        frame.push(0);
        frame.extend_from_slice(payload);
        frame
    }

    fn simple_reply(corr: u16, status: u16) -> Vec<u8> {
        let mut frame = Vec::with_capacity(8);
        frame.extend_from_slice(&8u16.to_le_bytes());
        frame.extend_from_slice(&0x8303u16.to_le_bytes());
        frame.extend_from_slice(&corr.to_le_bytes());
        frame.extend_from_slice(&status.to_le_bytes());
        frame
    }

    fn connect_pair() -> (TcpStream, SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let client = TcpStream::connect(address).expect("connect");
        (client, address)
    }

    #[test]
    fn claim_returns_descriptor_and_keeps_socket_open() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let claim = read_frame(&mut stream);
            assert_eq!(claim, framing::claim_frame());
            stream
                .write_all(&MockBox::claim_event())
                .expect("claim event");
            stream
        });

        let socket = AuraSocket::connect(address, Duration::from_secs(1)).expect("connect");
        let claim = socket
            .claim(Duration::from_secs(1))
            .expect("claim")
            .expect("claim event");
        assert!(claim.ok());
        assert!(claim.device_descriptor().is_some());
        drop(socket);
        drop(server.join().expect("server"));
    }

    #[test]
    fn concurrent_replies_match_correlation_not_arrival_order() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            assert_eq!(read_frame(&mut stream), framing::claim_frame());
            stream
                .write_all(&MockBox::claim_event())
                .expect("claim event");

            let first = read_frame(&mut stream);
            let second = read_frame(&mut stream);
            let requests = [first, second];
            let bulk = requests
                .iter()
                .find(|frame| u16::from_le_bytes([frame[2], frame[3]]) == op::BULK_IN)
                .expect("bulk request");
            let control = requests
                .iter()
                .find(|frame| u16::from_le_bytes([frame[2], frame[3]]) == op::CONTROL)
                .expect("control request");
            let bulk_corr = u16::from_le_bytes([bulk[4], bulk[5]]);
            let control_corr = u16::from_le_bytes([control[4], control[5]]);
            assert_eq!(u16::from_le_bytes([control[15], control[16]]), 4);

            // Reply to bulk first even though control was read first.
            stream
                .write_all(&reply(bulk_corr, 0, &[9, 8, 7]))
                .expect("bulk reply");
            stream
                .write_all(&reply(control_corr, 0, &[1, 2, 3, 4]))
                .expect("control reply");
        });

        let socket =
            Arc::new(AuraSocket::connect(address, Duration::from_secs(1)).expect("connect"));
        socket
            .claim(Duration::from_secs(1))
            .expect("claim")
            .expect("claim event");

        let control_socket = Arc::clone(&socket);
        let control = thread::spawn(move || {
            control_socket.control(0x80, 0x06, 0x0200, 0, 4, Duration::from_secs(1))
        });
        let bulk_socket = Arc::clone(&socket);
        let bulk = thread::spawn(move || bulk_socket.bulk_in(0x81, 3, Duration::from_secs(1)));

        let control = control
            .join()
            .expect("control thread")
            .expect("control reply");
        let bulk = bulk.join().expect("bulk thread").expect("bulk reply");
        assert_eq!(control.payload, vec![1, 2, 3, 4]);
        assert_eq!(bulk.payload, vec![9, 8, 7]);
        assert_eq!(socket.pending_count(), 0);
        drop(socket);
        server.join().expect("server");
    }

    #[test]
    fn missing_claim_event_does_not_fail_claim() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            assert_eq!(read_frame(&mut stream), framing::claim_frame());
            thread::sleep(Duration::from_millis(100));
        });

        let socket = AuraSocket::connect(address, Duration::from_secs(1)).expect("connect");
        let claim = socket
            .claim(Duration::from_millis(20))
            .expect("claim marker accepted");
        assert!(claim.is_none());
        drop(socket);
        server.join().expect("server");
    }

    #[test]
    fn timeout_removes_pending_request() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let _ = read_frame(&mut stream);
            thread::sleep(Duration::from_millis(100));
        });

        let socket = AuraSocket::connect(address, Duration::from_secs(1)).expect("connect");
        let error = socket
            .bulk_in(0x81, 4, Duration::from_millis(20))
            .expect_err("timeout");
        assert!(matches!(error, AuraError::Timeout { .. }));
        assert_eq!(socket.pending_count(), 0);
        drop(socket);
        server.join().expect("server");
    }

    #[test]
    fn close_wakes_pending_request() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let _ = read_frame(&mut stream);
            thread::sleep(Duration::from_millis(100));
        });

        let socket =
            Arc::new(AuraSocket::connect(address, Duration::from_secs(1)).expect("connect"));
        let request_socket = Arc::clone(&socket);
        let request =
            thread::spawn(move || request_socket.bulk_in(0x81, 4, Duration::from_secs(2)));
        thread::sleep(Duration::from_millis(20));
        socket.close();
        let error = request.join().expect("request thread").expect_err("closed");
        assert!(matches!(error, AuraError::Closed));
        server.join().expect("server");
    }

    #[test]
    fn oversized_bulk_is_rejected_without_writing() {
        let (client, _) = connect_pair();
        let socket = AuraSocket::from_stream(client).expect("socket");
        assert!(matches!(
            socket.bulk_out(0x02, &vec![0; MAX_XFER + 1], Duration::from_secs(1)),
            Err(AuraError::Protocol(_))
        ));
        assert_eq!(socket.pending_count(), 0);
    }

    #[test]
    fn set_config_uses_configuration_payload() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let frame = read_frame(&mut stream);
            assert_eq!(u16::from_le_bytes([frame[2], frame[3]]), op::SET_CONFIG);
            assert_eq!(frame[8], 1);
            let corr = u16::from_le_bytes([frame[4], frame[5]]);
            stream.write_all(&simple_reply(corr, 0)).expect("reply");
        });

        let socket = AuraSocket::connect(address, Duration::from_secs(1)).expect("connect");
        let response = socket
            .set_config(1, Duration::from_secs(1))
            .expect("set config");
        assert!(response.ok());
        drop(socket);
        server.join().expect("server");
    }
}
