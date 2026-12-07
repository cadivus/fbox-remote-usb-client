//! USB/IP server: export, concurrent URB forwarding, and UNLINK.
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::sync::{mpsc, Arc};
use std::thread;

use crate::wire::{
    cmd, direction, oc, HeaderBasic, OpCommon, RetSubmit, RetUnlink, SubmitCmd, UnlinkCmd,
    UsbDevice, UsbInterface, BUSID_LEN, URB_HEADER_LEN,
};

/// Linux errno values used by USB/IP completions.
pub mod errno {
    pub const EINVAL: i32 = -22;
    pub const EIO: i32 = -5;
    pub const ENODEV: i32 = -19;
    pub const EPIPE: i32 = -32;
    pub const EPROTO: i32 = -71;
    pub const EALREADY: i32 = -114;
    pub const ETIMEDOUT: i32 = -110;
    pub const EOPNOTSUPP: i32 = -95;
    pub const ECONNRESET: i32 = -104;
}

/// Maximum transfer payload accepted from one URB. Linux USB requests are
/// much smaller; limit prevents malformed input from forcing huge allocation.
pub const MAX_URB_DATA: usize = 16 * 1024 * 1024;

/// One USB transfer request submitted by the USB/IP host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrbRequest {
    /// USB/IP sequence number.
    pub seqnum: u32,
    /// `0` = host to device, `1` = device to host.
    pub direction: u32,
    /// Endpoint address, including direction bit where applicable.
    pub endpoint: u32,
    /// Eight-byte USB control setup packet.
    pub setup: [u8; 8],
    /// Expected IN length or actual OUT length.
    pub transfer_length: usize,
    /// OUT payload. Empty for IN requests.
    pub out_data: Vec<u8>,
    /// Isochronous packet count. Non-zero is unsupported.
    pub number_of_packets: i32,
}

/// One completed USB transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrbCompletion {
    /// Driver-visible status. Zero means success; negative values are Linux
    /// errno values.
    pub status: i32,
    /// Bytes transferred. For successful OUT requests this equals
    /// `out_data.len()`.
    pub actual_length: usize,
    /// IN payload.
    pub data: Vec<u8>,
}

impl UrbCompletion {
    pub fn success(data: Vec<u8>) -> Self {
        let actual_length = data.len();
        Self {
            status: 0,
            actual_length,
            data,
        }
    }

    pub fn failed(status: i32) -> Self {
        Self {
            status,
            actual_length: 0,
            data: Vec::new(),
        }
    }
}

/// Backend failure that terminates one URB without terminating USB/IP session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendError {
    errno: i32,
    message: String,
}

impl BackendError {
    pub fn new(errno: i32, message: impl Into<String>) -> Self {
        Self {
            errno,
            message: message.into(),
        }
    }

    pub fn errno(&self) -> i32 {
        self.errno
    }
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "backend error {}: {}", self.errno, self.message)
    }
}

impl std::error::Error for BackendError {}

/// Device plus interface entries returned in a USB/IP device-list reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedDevice {
    /// USB/IP device descriptor.
    pub device: UsbDevice,
    /// One entry per interface, in descriptor order.
    pub interfaces: Vec<UsbInterface>,
}

/// Transport backend used by [`UsbIpServer`].
pub trait UrbBackend: Send + Sync + 'static {
    /// Device exported on this connection.
    fn device(&self) -> Result<ExportedDevice, BackendError>;

    /// Execute one ordinary USB request.
    fn submit(&self, request: &UrbRequest) -> Result<UrbCompletion, BackendError>;
}

/// USB/IP server error.
#[derive(Debug)]
pub enum ServerError {
    /// Socket or framing I/O failed.
    Io(io::Error),
    /// Peer sent an invalid USB/IP operation.
    Protocol(String),
    /// Backend could not describe exported device.
    Backend(BackendError),
}

impl std::fmt::Display for ServerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "USB/IP I/O: {error}"),
            Self::Protocol(message) => write!(f, "USB/IP protocol: {message}"),
            Self::Backend(error) => write!(f, "USB/IP backend: {error}"),
        }
    }
}

impl std::error::Error for ServerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Backend(error) => Some(error),
            Self::Protocol(_) => None,
        }
    }
}

impl From<io::Error> for ServerError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<BackendError> for ServerError {
    fn from(value: BackendError) -> Self {
        Self::Backend(value)
    }
}

struct SubmitWork {
    request: UrbRequest,
}

enum ServerEvent {
    Submit(SubmitWork),
    Unlink {
        request_seqnum: u32,
        target_seqnum: u32,
    },
    Completed {
        generation: u64,
        seqnum: u32,
        direction: u32,
        transfer_length: usize,
        out_length: usize,
        result: Result<UrbCompletion, BackendError>,
    },
    ReaderClosed(Option<String>),
}

/// USB/IP server for one exported device.
pub struct UsbIpServer<B: UrbBackend> {
    backend: Arc<B>,
    busid: String,
}

impl<T: UrbBackend + ?Sized> UrbBackend for std::sync::Arc<T> {
    fn device(&self) -> Result<ExportedDevice, BackendError> {
        (**self).device()
    }

    fn submit(&self, request: &UrbRequest) -> Result<UrbCompletion, BackendError> {
        (**self).submit(request)
    }
}

impl<B: UrbBackend> UsbIpServer<B> {
    pub fn new(backend: B, busid: impl Into<String>) -> Self {
        Self {
            backend: Arc::new(backend),
            busid: busid.into(),
        }
    }

    pub fn backend(&self) -> &Arc<B> {
        &self.backend
    }

    pub fn busid(&self) -> &str {
        &self.busid
    }

    /// Handle one USB/IP connection. Reader and writer may be two clones of one
    /// stream. Method blocks until peer closes or protocol fails.
    pub fn handle_connection(
        &self,
        mut reader: Box<dyn Read + Send + 'static>,
        mut writer: Box<dyn Write + Send + 'static>,
    ) -> Result<(), ServerError> {
        let mut common_bytes = [0u8; 8];
        read_exact(&mut reader, &mut common_bytes)?;
        let common = OpCommon::from_wire(common_bytes);
        if common.version() != crate::wire::USBIP_VERSION {
            return Err(ServerError::Protocol(format!(
                "unsupported USB/IP version 0x{:04x}",
                common.version()
            )));
        }

        match common.code() {
            oc::DEVLIST => self.handle_devlist(&mut writer),
            oc::IMPORT => {
                let mut requested_busid = [0u8; BUSID_LEN];
                read_exact(&mut reader, &mut requested_busid)?;
                let requested = decode_busid(&requested_busid);
                if requested != self.busid {
                    let reply = OpCommon::new(oc::REP_IMPORT, errno::ENODEV);
                    writer.write_all(&reply.to_wire())?;
                    writer.flush()?;
                    return Err(ServerError::Protocol(format!(
                        "unknown bus id {requested:?}"
                    )));
                }
                let exported = self.backend.device()?;
                if exported.device.busid() != self.busid {
                    return Err(ServerError::Protocol(format!(
                        "backend exports bus id {:?}, expected {:?}",
                        exported.device.busid(),
                        self.busid
                    )));
                }
                let device = exported.device;
                let reply = OpCommon::new(oc::REP_IMPORT, 0);
                writer.write_all(&reply.to_wire())?;
                writer.write_all(&device.to_wire())?;
                writer.flush()?;
                self.handle_urbs(reader, writer, device)
            }
            code => Err(ServerError::Protocol(format!(
                "unsupported operation 0x{code:04x}"
            ))),
        }
    }

    fn handle_devlist(
        &self,
        writer: &mut Box<dyn Write + Send + 'static>,
    ) -> Result<(), ServerError> {
        let exported = self.backend.device()?;
        if exported.device.busid() != self.busid {
            return Err(ServerError::Protocol(format!(
                "backend exports bus id {:?}, expected {:?}",
                exported.device.busid(),
                self.busid
            )));
        }
        if exported.interfaces.len() != exported.device.num_interfaces() as usize {
            return Err(ServerError::Protocol(format!(
                "device exports {} interfaces but descriptor declares {}",
                exported.interfaces.len(),
                exported.device.num_interfaces()
            )));
        }
        let reply = OpCommon::new(oc::REP_DEVLIST, 0);
        writer.write_all(&reply.to_wire())?;
        writer.write_all(&1u32.to_be_bytes())?;
        writer.write_all(&exported.device.to_wire())?;
        for interface in exported.interfaces {
            writer.write_all(&interface.to_wire())?;
        }
        writer.flush()?;
        Ok(())
    }

    fn handle_urbs(
        &self,
        reader: Box<dyn Read + Send + 'static>,
        mut writer: Box<dyn Write + Send + 'static>,
        device: UsbDevice,
    ) -> Result<(), ServerError> {
        let (sender, receiver) = mpsc::channel::<ServerEvent>();
        let reader_sender = sender.clone();
        let expected_devid = device.devid();
        thread::spawn(move || read_urb_events(reader, reader_sender, expected_devid));

        let mut next_generation = 1u64;
        // Latest generation for each USB/IP sequence. A duplicate sequence
        // cancels its older generation, preventing stale completions from
        // being mistaken for the new request.
        let mut latest: HashMap<u32, u64> = HashMap::new();
        // True means generation was cancelled and its completion must drop.
        let mut cancelled: HashMap<u64, bool> = HashMap::new();

        while let Ok(event) = receiver.recv() {
            match event {
                ServerEvent::Submit(work) => {
                    let generation = next_generation;
                    next_generation += 1;
                    if let Some(previous) = latest.insert(work.request.seqnum, generation) {
                        cancelled.insert(previous, true);
                    }
                    cancelled.insert(generation, false);

                    let backend = Arc::clone(&self.backend);
                    let sender = sender.clone();
                    let seqnum = work.request.seqnum;
                    let direction = work.request.direction;
                    let transfer_length = work.request.transfer_length;
                    let out_length = work.request.out_data.len();
                    thread::spawn(move || {
                        let result = backend.submit(&work.request);
                        let _ = sender.send(ServerEvent::Completed {
                            generation,
                            seqnum,
                            direction,
                            transfer_length,
                            out_length,
                            result,
                        });
                    });
                }
                ServerEvent::Unlink {
                    request_seqnum,
                    target_seqnum,
                } => {
                    let status = match latest.get(&target_seqnum).copied() {
                        Some(generation) => {
                            cancelled.insert(generation, true);
                            errno::ECONNRESET
                        }
                        None => 0,
                    };
                    let header = HeaderBasic::new(cmd::REP_UNLINK, request_seqnum, 0, 0, 0);
                    writer.write_all(&header.to_wire())?;
                    writer.write_all(&RetUnlink::new(status).to_wire())?;
                    writer.flush()?;
                }
                ServerEvent::Completed {
                    generation,
                    seqnum,
                    direction,
                    transfer_length,
                    out_length,
                    result,
                } => {
                    let was_cancelled = cancelled.get(&generation).copied().unwrap_or(true);
                    if was_cancelled {
                        cancelled.remove(&generation);
                        if latest.get(&seqnum) == Some(&generation) {
                            latest.remove(&seqnum);
                        }
                        continue;
                    }
                    cancelled.remove(&generation);
                    if latest.get(&seqnum) == Some(&generation) {
                        latest.remove(&seqnum);
                    }

                    let mut completion = match result {
                        Ok(completion) => completion,
                        Err(error) => UrbCompletion::failed(error.errno()),
                    };
                    if completion.status == 0 {
                        if direction == direction::OUT {
                            // Driver retries forever when successful OUT
                            // reports zero bytes. Enforce exact bytes written.
                            completion.actual_length = out_length;
                            completion.data.clear();
                        } else {
                            completion.data.truncate(transfer_length);
                            completion.actual_length = completion.data.len();
                        }
                    } else {
                        completion.actual_length = 0;
                        completion.data.clear();
                    }
                    write_submit_reply(&mut writer, seqnum, completion)?;
                }
                ServerEvent::ReaderClosed(error) => {
                    if let Some(error) = error {
                        return Err(ServerError::Protocol(error));
                    }
                    break;
                }
            }
        }
        Ok(())
    }
}

fn write_submit_reply(
    writer: &mut Box<dyn Write + Send + 'static>,
    seqnum: u32,
    completion: UrbCompletion,
) -> Result<(), ServerError> {
    let header = HeaderBasic::new(cmd::REP_SUBMIT, seqnum, 0, 0, 0);
    let reply = RetSubmit::new(completion.status, completion.actual_length as i32);
    writer.write_all(&header.to_wire())?;
    writer.write_all(&reply.to_wire())?;
    if completion.status == 0 && !completion.data.is_empty() {
        writer.write_all(&completion.data)?;
    }
    writer.flush()?;
    Ok(())
}

fn read_urb_events(
    mut reader: Box<dyn Read + Send + 'static>,
    sender: mpsc::Sender<ServerEvent>,
    expected_devid: u32,
) {
    loop {
        let mut header_bytes = [0u8; URB_HEADER_LEN];
        match read_exact(&mut reader, &mut header_bytes) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                let _ = sender.send(ServerEvent::ReaderClosed(None));
                return;
            }
            Err(error) => {
                let _ = sender.send(ServerEvent::ReaderClosed(Some(error.to_string())));
                return;
            }
        }

        let basic: [u8; 20] = header_bytes[..20].try_into().expect("20-byte header");
        let body: [u8; 28] = header_bytes[20..].try_into().expect("28-byte body");
        let header = HeaderBasic::from_wire(basic);
        match header.command() {
            cmd::SUBMIT => {
                let command = SubmitCmd::from_wire(body);
                let length = command.transfer_buffer_length();
                if length < 0 || length as usize > MAX_URB_DATA {
                    let _ = sender.send(ServerEvent::ReaderClosed(Some(format!(
                        "invalid URB length {length}"
                    ))));
                    return;
                }
                if header.devid() != expected_devid {
                    let _ = sender.send(ServerEvent::ReaderClosed(Some(format!(
                        "URB device id 0x{:08x} does not match export 0x{expected_devid:08x}",
                        header.devid()
                    ))));
                    return;
                }
                if header.direction() != direction::OUT && header.direction() != direction::IN {
                    let _ = sender.send(ServerEvent::ReaderClosed(Some(format!(
                        "invalid URB direction {}",
                        header.direction()
                    ))));
                    return;
                }
                if command.number_of_packets() > 0 {
                    let _ = sender.send(ServerEvent::ReaderClosed(Some(
                        "isochronous URBs are unsupported".to_string(),
                    )));
                    return;
                }

                let out_data = if header.direction() == direction::OUT {
                    let mut data = vec![0u8; length as usize];
                    if let Err(error) = read_exact(&mut reader, &mut data) {
                        let _ = sender.send(ServerEvent::ReaderClosed(Some(error.to_string())));
                        return;
                    }
                    data
                } else {
                    Vec::new()
                };
                let request = UrbRequest {
                    seqnum: header.seqnum(),
                    direction: header.direction(),
                    endpoint: header.ep(),
                    setup: *command.setup(),
                    transfer_length: length as usize,
                    out_data,
                    number_of_packets: command.number_of_packets(),
                };
                // Generation is assigned by event loop.
                let _ = sender.send(ServerEvent::Submit(SubmitWork { request }));
            }
            cmd::UNLINK => {
                let command = UnlinkCmd::from_wire(body);
                let _ = sender.send(ServerEvent::Unlink {
                    request_seqnum: header.seqnum(),
                    target_seqnum: command.unlink_seqnum(),
                });
            }
            command => {
                let _ = sender.send(ServerEvent::ReaderClosed(Some(format!(
                    "unsupported URB command 0x{command:08x}"
                ))));
                return;
            }
        }
    }
}

fn read_exact(reader: &mut impl Read, buffer: &mut [u8]) -> io::Result<()> {
    let mut offset = 0;
    while offset < buffer.len() {
        let read = reader.read(&mut buffer[offset..])?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "short USB/IP read",
            ));
        }
        offset += read;
    }
    Ok(())
}

fn encode_busid(busid: &str) -> [u8; BUSID_LEN] {
    let mut bytes = [0u8; BUSID_LEN];
    let source = busid.as_bytes();
    let length = source.len().min(BUSID_LEN - 1);
    bytes[..length].copy_from_slice(&source[..length]);
    bytes
}

fn decode_busid(bytes: &[u8; BUSID_LEN]) -> String {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Barrier, Mutex};
    use std::time::Duration;

    fn test_device() -> UsbDevice {
        UsbDevice::new(
            "/sys/devices/platform/vhci_hcd.0/usb1/1-1",
            "1-1",
            1,
            2,
            3,
            0x04a9,
            0x1904,
            0x0603,
            0xff,
            0xff,
            0xff,
            1,
            1,
            1,
        )
        .expect("device")
    }

    fn test_export() -> ExportedDevice {
        ExportedDevice {
            device: test_device(),
            interfaces: vec![UsbInterface::new(0xff, 0x50, 0x00)],
        }
    }

    struct StaticBackend;

    impl StaticBackend {
        fn new() -> Self {
            Self
        }
    }

    impl UrbBackend for StaticBackend {
        fn device(&self) -> Result<ExportedDevice, BackendError> {
            Ok(test_export())
        }

        fn submit(&self, request: &UrbRequest) -> Result<UrbCompletion, BackendError> {
            if request.direction == direction::IN {
                Ok(UrbCompletion::success(vec![0xaa; request.transfer_length]))
            } else {
                Ok(UrbCompletion::success(Vec::new()))
            }
        }
    }

    fn start_server<B: UrbBackend>(
        backend: B,
    ) -> (
        std::os::unix::net::UnixStream,
        std::thread::JoinHandle<Result<(), ServerError>>,
    ) {
        let (client, server_stream) = std::os::unix::net::UnixStream::pair().expect("socketpair");
        let reader = server_stream.try_clone().expect("clone reader");
        let server = Arc::new(UsbIpServer::new(backend, "1-1"));
        let handle = thread::spawn(move || {
            server.handle_connection(Box::new(reader), Box::new(server_stream))
        });
        (client, handle)
    }

    fn write_submit(
        stream: &mut std::os::unix::net::UnixStream,
        seqnum: u32,
        direction: u32,
        endpoint: u32,
        setup: [u8; 8],
        data: &[u8],
    ) {
        write_submit_with_length(stream, seqnum, direction, endpoint, setup, data.len(), data);
    }

    fn write_submit_with_length(
        stream: &mut std::os::unix::net::UnixStream,
        seqnum: u32,
        direction: u32,
        endpoint: u32,
        setup: [u8; 8],
        transfer_length: usize,
        data: &[u8],
    ) {
        let header = HeaderBasic::new(
            cmd::SUBMIT,
            seqnum,
            test_device().devid(),
            direction,
            endpoint,
        );
        let command = SubmitCmd::new(direction, transfer_length as i32, 0, 0, 0, setup);
        stream.write_all(&header.to_wire()).expect("write header");
        stream.write_all(&command.to_wire()).expect("write body");
        if direction == direction::OUT {
            stream.write_all(data).expect("write data");
        }
    }

    fn read_submit_reply(
        stream: &mut std::os::unix::net::UnixStream,
        has_in_data: bool,
    ) -> (u32, RetSubmit, Vec<u8>) {
        let mut bytes = [0u8; URB_HEADER_LEN];
        stream.read_exact(&mut bytes).expect("read reply");
        let basic: [u8; 20] = bytes[..20].try_into().expect("basic");
        let body: [u8; 28] = bytes[20..].try_into().expect("body");
        let header = HeaderBasic::from_wire(basic);
        let reply = RetSubmit::from_wire(body);
        let mut data = Vec::new();
        if has_in_data && reply.actual_length() > 0 {
            data.resize(reply.actual_length() as usize, 0);
            stream.read_exact(&mut data).expect("read IN data");
        }
        (header.seqnum(), reply, data)
    }

    #[test]
    fn devlist_reply_has_exact_linux_layout() {
        let (mut client, handle) = start_server(StaticBackend::new());
        let request = OpCommon::new(oc::DEVLIST, 0);
        client.write_all(&request.to_wire()).expect("request");

        let mut common = [0u8; 8];
        client.read_exact(&mut common).expect("common");
        assert_eq!(OpCommon::from_wire(common).code(), oc::REP_DEVLIST);
        let mut count = [0u8; 4];
        client.read_exact(&mut count).expect("count");
        assert_eq!(u32::from_be_bytes(count), 1);
        let mut device = [0u8; 312];
        client.read_exact(&mut device).expect("device");
        assert_eq!(UsbDevice::from_wire(device), test_device());
        let mut interface = [0u8; 4];
        client.read_exact(&mut interface).expect("interface");
        assert_eq!(interface, [0xff, 0x50, 0x00, 0]);

        drop(client);
        handle.join().expect("server").expect("server result");
    }

    #[test]
    fn import_reply_exports_device() {
        let (mut client, handle) = start_server(StaticBackend::new());
        let request = OpCommon::new(oc::IMPORT, 0);
        client.write_all(&request.to_wire()).expect("request");
        client.write_all(&encode_busid("1-1")).expect("busid");

        let mut common = [0u8; 8];
        client.read_exact(&mut common).expect("common");
        assert_eq!(OpCommon::from_wire(common).code(), oc::REP_IMPORT);
        assert_eq!(OpCommon::from_wire(common).status(), 0);
        let mut device = [0u8; 312];
        client.read_exact(&mut device).expect("device");
        assert_eq!(UsbDevice::from_wire(device), test_device());

        drop(client);
        handle.join().expect("server").expect("server result");
    }

    struct ConcurrentBackend {
        barrier: Barrier,
        second_started: Mutex<mpsc::Sender<()>>,
        release_first: Mutex<mpsc::Receiver<()>>,
    }

    impl UrbBackend for ConcurrentBackend {
        fn device(&self) -> Result<ExportedDevice, BackendError> {
            Ok(test_export())
        }

        fn submit(&self, request: &UrbRequest) -> Result<UrbCompletion, BackendError> {
            self.barrier.wait();
            if request.seqnum == 1 {
                self.release_first
                    .lock()
                    .expect("release lock")
                    .recv()
                    .expect("release");
                Ok(UrbCompletion::success(Vec::new()))
            } else {
                self.second_started
                    .lock()
                    .expect("signal lock")
                    .send(())
                    .ok();
                Ok(UrbCompletion::success(vec![1, 2, 3]))
            }
        }
    }

    fn run_concurrent_pair(first_endpoint: u32) {
        let (second_tx, second_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let backend = ConcurrentBackend {
            barrier: Barrier::new(2),
            second_started: Mutex::new(second_tx),
            release_first: Mutex::new(release_rx),
        };
        let (mut client, handle) = start_server(backend);

        let request = OpCommon::new(oc::IMPORT, 0);
        client.write_all(&request.to_wire()).expect("request");
        client.write_all(&encode_busid("1-1")).expect("busid");
        let mut common = [0u8; 8];
        client.read_exact(&mut common).expect("common");
        let mut device = [0u8; 312];
        client.read_exact(&mut device).expect("device");

        write_submit(
            &mut client,
            1,
            direction::OUT,
            first_endpoint,
            [0x00, 0x09, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00],
            &[0xaa, 0xbb],
        );
        write_submit_with_length(&mut client, 2, direction::IN, 0x81, [0; 8], 3, &[]);

        second_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("second started");
        let (seqnum, reply, data) = read_submit_reply(&mut client, true);
        assert_eq!(seqnum, 2, "out-of-order completion arrives first");
        assert_eq!(reply.status(), 0);
        assert_eq!(reply.actual_length(), 3);
        assert_eq!(data, vec![1, 2, 3]);

        release_tx.send(()).expect("release first");
        drop(client);
        let _ = handle.join();
    }

    #[test]
    fn concurrent_control_and_bulk_complete_out_of_order() {
        run_concurrent_pair(0);
    }

    #[test]
    fn concurrent_bulk_in_and_out_complete_out_of_order() {
        run_concurrent_pair(0x02);
    }

    struct BlockingBackend {
        started: Mutex<mpsc::Sender<()>>,
        release: Mutex<mpsc::Receiver<()>>,
    }

    impl UrbBackend for BlockingBackend {
        fn device(&self) -> Result<ExportedDevice, BackendError> {
            Ok(test_export())
        }

        fn submit(&self, _request: &UrbRequest) -> Result<UrbCompletion, BackendError> {
            self.started.lock().expect("started lock").send(()).ok();
            self.release
                .lock()
                .expect("release lock")
                .recv()
                .expect("release");
            Ok(UrbCompletion::success(vec![0x55; 4]))
        }
    }

    #[test]
    fn unlink_reply_suppresses_late_submit_completion() {
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let backend = BlockingBackend {
            started: Mutex::new(started_tx),
            release: Mutex::new(release_rx),
        };
        let (mut client, handle) = start_server(backend);

        let request = OpCommon::new(oc::IMPORT, 0);
        client.write_all(&request.to_wire()).expect("request");
        client.write_all(&encode_busid("1-1")).expect("busid");
        let mut common = [0u8; 8];
        client.read_exact(&mut common).expect("common");
        let mut device = [0u8; 312];
        client.read_exact(&mut device).expect("device");

        write_submit_with_length(&mut client, 10, direction::IN, 0x81, [0; 8], 4, &[]);
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("backend started");

        let unlink_header = HeaderBasic::new(cmd::UNLINK, 11, test_device().devid(), 0, 0);
        client
            .write_all(&unlink_header.to_wire())
            .expect("unlink header");
        client
            .write_all(&UnlinkCmd::new(10).to_wire())
            .expect("unlink body");

        let mut bytes = [0u8; URB_HEADER_LEN];
        client.read_exact(&mut bytes).expect("unlink reply");
        let basic: [u8; 20] = bytes[..20].try_into().expect("basic");
        let body: [u8; 28] = bytes[20..].try_into().expect("body");
        let header = HeaderBasic::from_wire(basic);
        assert_eq!(header.command(), cmd::REP_UNLINK);
        assert_eq!(header.seqnum(), 11);
        assert_eq!(RetUnlink::from_wire(body).status(), errno::ECONNRESET);

        release_tx.send(()).expect("release");
        client
            .set_read_timeout(Some(Duration::from_millis(200)))
            .expect("timeout");
        let mut late = [0u8; URB_HEADER_LEN];
        let result = client.read(&mut late);
        assert!(
            matches!(
                result,
                Err(ref error)
                    if error.kind() == io::ErrorKind::WouldBlock
                        || error.kind() == io::ErrorKind::TimedOut
            ),
            "cancelled URB must not receive RET_SUBMIT, got {result:?}"
        );

        drop(client);
        let _ = handle.join();
    }

    struct WrongLengthBackend;

    impl UrbBackend for WrongLengthBackend {
        fn device(&self) -> Result<ExportedDevice, BackendError> {
            Ok(test_export())
        }

        fn submit(&self, _request: &UrbRequest) -> Result<UrbCompletion, BackendError> {
            // Deliberately wrong: server must enforce successful OUT length.
            Ok(UrbCompletion {
                status: 0,
                actual_length: 0,
                data: Vec::new(),
            })
        }
    }

    #[test]
    fn successful_bulk_out_reports_bytes_written() {
        let (mut client, handle) = start_server(WrongLengthBackend);
        let request = OpCommon::new(oc::IMPORT, 0);
        client.write_all(&request.to_wire()).expect("request");
        client.write_all(&encode_busid("1-1")).expect("busid");
        let mut common = [0u8; 8];
        client.read_exact(&mut common).expect("common");
        let mut device = [0u8; 312];
        client.read_exact(&mut device).expect("device");

        let payload = [0x8c, 0x14, 0x29, 0x1c];
        write_submit(&mut client, 7, direction::OUT, 0x02, [0; 8], &payload);
        let (seqnum, reply, _) = read_submit_reply(&mut client, false);
        assert_eq!(seqnum, 7);
        assert_eq!(reply.status(), 0);
        assert_eq!(reply.actual_length(), payload.len() as i32);

        drop(client);
        let _ = handle.join();
    }

    struct DisconnectBackend;

    impl UrbBackend for DisconnectBackend {
        fn device(&self) -> Result<ExportedDevice, BackendError> {
            Ok(test_export())
        }

        fn submit(&self, _request: &UrbRequest) -> Result<UrbCompletion, BackendError> {
            Err(BackendError::new(errno::ENODEV, "device disconnected"))
        }
    }

    #[test]
    fn device_disconnect_maps_to_enodev() {
        let (mut client, handle) = start_server(DisconnectBackend);
        let request = OpCommon::new(oc::IMPORT, 0);
        client.write_all(&request.to_wire()).expect("request");
        client.write_all(&encode_busid("1-1")).expect("busid");
        let mut common = [0u8; 8];
        client.read_exact(&mut common).expect("common");
        let mut device = [0u8; 312];
        client.read_exact(&mut device).expect("device");

        write_submit(&mut client, 3, direction::IN, 0x81, [0; 8], &[]);
        let (_, reply, _) = read_submit_reply(&mut client, true);
        assert_eq!(reply.status(), errno::ENODEV);

        drop(client);
        let _ = handle.join();
    }

    #[test]
    fn backend_error_keeps_message_out_of_wire() {
        let error = BackendError::new(errno::EIO, "secret internal detail");
        assert_eq!(error.errno(), errno::EIO);
        assert!(error.to_string().contains("secret internal detail"));
        assert!(!error.to_string().contains("password"));
    }

    #[test]
    fn busid_encoding_is_fixed_and_nul_terminated() {
        let bytes = encode_busid("1-1");
        assert_eq!(bytes.len(), BUSID_LEN);
        assert_eq!(&bytes[..3], b"1-1");
        assert!(bytes[3..].iter().all(|byte| *byte == 0));
        assert_eq!(decode_busid(&bytes), "1-1");
    }
}
