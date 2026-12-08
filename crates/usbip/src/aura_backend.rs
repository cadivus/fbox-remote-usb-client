//! Maps USB transfer requests onto the control backend as framed I/O.
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use aura_proto::framing::{status as aura_status, Reply, MAX_XFER};
use aura_proto::session::{AuraError, AuraSocket};
use aura_proto::upnp_client::AuraUpnpClient;

use crate::server::{BackendError, ExportedDevice, UrbBackend, UrbCompletion, UrbRequest};
use crate::wire::{direction, UsbDevice, UsbInterface};

/// Linux errno values used in USB/IP completions.
mod errno {
    pub const EIO: i32 = -5;
    pub const ENODEV: i32 = -19;
    pub const EPIPE: i32 = -32;
    pub const ETIMEDOUT: i32 = -110;
}
pub struct AuraBackendConfig {
    pub box_address: SocketAddr,
    /// UPnP HTTP control port.
    pub upnp_port: u16,
    pub data_port: u16,
    /// Box username for HTTP Digest.
    pub user: String,
    /// Box password. Never logged.
    pub password: String,
    /// Index in box `GetDeviceByIndex` list.
    pub device_index: usize,
    /// USB/IP bus id advertised to `vhci_hcd`.
    pub busid: String,
    /// Synthetic USB bus number used in USB/IP device id.
    pub busnum: u32,
    /// Synthetic USB device number used in USB/IP device id.
    pub devnum: u32,
    /// USB speed advertised to `vhci_hcd`.
    pub speed: u32,
    /// Timeout for one USB transfer.
    pub transfer_timeout: Duration,
    pub claim_timeout: Duration,
    /// Called once when TCP session closes or fails irrecoverably.
    pub on_session_lost: Option<SessionLostCallback>,
}
pub type SessionLostCallback = Arc<dyn Fn() + Send + Sync>;

impl AuraBackendConfig {
    pub fn new(
        box_address: SocketAddr,
        user: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        Self {
            box_address,
            upnp_port: aura_proto::UPNP_PORT,
            data_port: aura_proto::AURA_DATA_PORT,
            user: user.into(),
            password: password.into(),
            device_index: 0,
            busid: "1-1".to_string(),
            busnum: 1,
            devnum: 2,
            speed: 3,
            transfer_timeout: Duration::from_secs(3),
            claim_timeout: Duration::from_secs(1),
            on_session_lost: None,
        }
    }
}
pub struct AuraBackend {
    socket: Arc<AuraSocket>,
    exported: ExportedDevice,
    transfer_timeout: Duration,
    transferred: AtomicBool,
    session_lost_notified: AtomicBool,
    on_session_lost: Option<SessionLostCallback>,
}

impl AuraBackend {
    pub fn open(config: &AuraBackendConfig) -> Result<Self, BackendError> {
        let mut upnp = AuraUpnpClient::with_port(
            config.box_address,
            config.upnp_port,
            config.user.clone(),
            config.password.clone(),
        );
        let device_info = upnp.device_by_index(config.device_index).map_err(|error| {
            BackendError::new(errno::EIO, format!("UPnP device lookup: {error}"))
        })?;
        let handle = device_info
            .get("NewDeviceHandle")
            .ok_or_else(|| BackendError::new(errno::EIO, "UPnP device has no handle"))?
            .parse::<u16>()
            .map_err(|_| BackendError::new(errno::EIO, "UPnP device handle is not decimal u16"))?;
        if handle != u16::MAX {
            return Err(BackendError::new(
                errno::EIO,
                format!("unsupported AURA handle {handle}; expected 65535"),
            ));
        }

        let data_address = SocketAddr::new(config.box_address.ip(), config.data_port);
        let socket = AuraSocket::connect(data_address, config.transfer_timeout)
            .map_err(|error| BackendError::new(errno::ENODEV, format!("AURA connect: {error}")))?;
        let claim = socket
            .claim(config.claim_timeout)
            .map_err(|error| BackendError::new(errno::ENODEV, format!("AURA claim: {error}")))?;
        if let Some(claim) = claim {
            if !claim.ok() {
                return Err(BackendError::new(
                    errno::EIO,
                    format!("AURA claim status 0x{:04x}", claim.status),
                ));
            }
        }
        let connect = upnp.connect_device(handle).map_err(|error| {
            BackendError::new(errno::EIO, format!("UPnP ConnectDevice: {error}"))
        })?;
        if !connect_response_is_success(&connect) {
            let status = connect
                .get("NewStatus")
                .map(String::as_str)
                .unwrap_or("unknown");
            return Err(BackendError::new(
                errno::EIO,
                format!("UPnP ConnectDevice status {status}"),
            ));
        }

        let device_reply = socket.control(0x80, 0x06, 0x0100, 0, 18, config.transfer_timeout);
        let device_descriptor = match device_reply {
            Ok(reply) if reply.ok() && reply.payload.len() >= 18 => reply.payload,
            Ok(reply) => {
                return Err(BackendError::new(
                    errno::EIO,
                    format!(
                        "AURA device descriptor failed (status 0x{:04x}, {} bytes)",
                        reply.status,
                        reply.payload.len()
                    ),
                ))
            }
            Err(error) => return Err(transfer_error(error, true)),
        };
        let config_reply = socket.control(0x80, 0x06, 0x0200, 0, 255, config.transfer_timeout);
        let config_descriptor = match config_reply {
            Ok(reply) if reply.ok() && reply.payload.len() >= 9 => reply.payload,
            Ok(reply) => {
                return Err(BackendError::new(
                    errno::EIO,
                    format!(
                        "AURA config descriptor failed (status 0x{:04x}, {} bytes)",
                        reply.status,
                        reply.payload.len()
                    ),
                ))
            }
            Err(error) => return Err(transfer_error(error, true)),
        };
        let metadata = parse_descriptors(&device_descriptor, &config_descriptor)?;
        let configuration_value = metadata.configuration_value;

        let set_config = socket
            .set_config(configuration_value, config.transfer_timeout)
            .map_err(|error| transfer_error(error, true))?;
        if !set_config.ok() {
            return Err(BackendError::new(
                map_aura_status(set_config.status),
                format!("AURA set-config status 0x{:04x}", set_config.status),
            ));
        }

        let path = format!("/sys/devices/platform/vhci_hcd.0/usb1/{}", config.busid);
        let device = UsbDevice::new(
            &path,
            &config.busid,
            config.busnum,
            config.devnum,
            config.speed,
            metadata.vendor_id,
            metadata.product_id,
            metadata.bcd_device,
            metadata.device_class,
            metadata.device_subclass,
            metadata.device_protocol,
            configuration_value,
            metadata.num_configurations,
            metadata.interfaces.len() as u8,
        )
        .map_err(|message| BackendError::new(errno::EIO, message))?;
        Ok(Self {
            socket: Arc::new(socket),
            exported: ExportedDevice {
                device,
                interfaces: metadata.interfaces,
            },
            transfer_timeout: config.transfer_timeout,
            transferred: AtomicBool::new(true),
            session_lost_notified: AtomicBool::new(false),
            on_session_lost: config.on_session_lost.clone(),
        })
    }
    pub fn device_start(&self) -> Result<Reply, BackendError> {
        let reply = self
            .socket
            .device_start(self.transfer_timeout)
            .map_err(|error| self.transfer_error(error, true))?;
        self.transferred.store(true, Ordering::Release);
        if !reply.ok() {
            return Err(BackendError::new(
                map_aura_status(reply.status),
                format!("AURA device-start status 0x{:04x}", reply.status),
            ));
        }
        Ok(reply)
    }
    pub fn set_configuration(&self, configuration: u8) -> Result<Reply, BackendError> {
        let reply = self
            .socket
            .set_config(configuration, self.transfer_timeout)
            .map_err(|error| self.transfer_error(error, true))?;
        self.transferred.store(true, Ordering::Release);
        if !reply.ok() {
            return Err(BackendError::new(
                map_aura_status(reply.status),
                format!("AURA set-config status 0x{:04x}", reply.status),
            ));
        }
        Ok(reply)
    }
    pub fn transferred(&self) -> bool {
        self.transferred.load(Ordering::Acquire)
    }

    fn transfer_error(&self, error: AuraError, control: bool) -> BackendError {
        let session_lost = matches!(error, AuraError::Closed | AuraError::Io(_))
            || (control && matches!(error, AuraError::Timeout { .. }));
        if session_lost {
            self.notify_session_lost();
        }
        transfer_error(error, control)
    }

    fn notify_session_lost(&self) {
        if self
            .session_lost_notified
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            if let Some(callback) = &self.on_session_lost {
                callback();
            }
        }
    }

    fn submit_control(
        &self,
        request: &UrbRequest,
        timeout: Duration,
    ) -> Result<UrbCompletion, BackendError> {
        let bm = request.setup[0];
        let setup_request = request.setup[1];
        let w_value = u16::from_le_bytes([request.setup[2], request.setup[3]]);
        let w_index = u16::from_le_bytes([request.setup[4], request.setup[5]]);
        let w_length = u16::from_le_bytes([request.setup[6], request.setup[7]]);

        let reply = if request.direction == direction::OUT && !request.out_data.is_empty() {
            self.socket.control_out(
                bm,
                setup_request,
                w_value,
                w_index,
                &request.out_data,
                timeout,
            )
        } else {
            let length = if w_length == 0 {
                request.transfer_length.min(u16::MAX as usize) as u16
            } else {
                w_length
            };
            self.socket
                .control(bm, setup_request, w_value, w_index, length, timeout)
        };
        let reply = reply.map_err(|error| self.transfer_error(error, true))?;
        self.transferred.store(true, Ordering::Release);
        if !reply.ok() {
            return Err(BackendError::new(
                map_aura_status(reply.status),
                format!("AURA control status 0x{:04x}", reply.status),
            ));
        }
        if bm == 0x00 && setup_request == 0x09 && w_value != 0 {
            let configuration = w_value as u8;
            let reclaimed = self
                .socket
                .set_config(configuration, timeout)
                .map_err(|error| self.transfer_error(error, true))?;
            if !reclaimed.ok() {
                return Err(BackendError::new(
                    map_aura_status(reclaimed.status),
                    format!(
                        "AURA re-claim after SET_CONFIGURATION({configuration}) failed with status 0x{:04x}",
                        reclaimed.status
                    ),
                ));
            }
        }

        if request.direction == direction::IN {
            Ok(UrbCompletion::success(reply.payload))
        } else {
            Ok(UrbCompletion::success(Vec::new()))
        }
    }

    fn submit_bulk_in(
        &self,
        request: &UrbRequest,
        timeout: Duration,
    ) -> Result<UrbCompletion, BackendError> {
        let mut data = Vec::with_capacity(request.transfer_length);
        let mut remaining = request.transfer_length;
        while remaining > 0 {
            let wanted = remaining.min(MAX_XFER);
            let reply = self
                .socket
                .bulk_in(request.endpoint as u8, wanted, timeout)
                .map_err(|error| self.transfer_error(error, false))?;
            self.transferred.store(true, Ordering::Release);
            if !reply.ok() {
                if data.is_empty() {
                    return Err(BackendError::new(
                        map_aura_status(reply.status),
                        format!("AURA bulk-IN status 0x{:04x}", reply.status),
                    ));
                }
                break;
            }
            let received = reply.payload.len();
            data.extend_from_slice(&reply.payload);
            remaining = remaining.saturating_sub(received);
            if received < wanted {
                break;
            }
        }
        Ok(UrbCompletion::success(data))
    }

    fn submit_bulk_out(
        &self,
        request: &UrbRequest,
        timeout: Duration,
    ) -> Result<UrbCompletion, BackendError> {
        let mut offset = 0;
        while offset < request.out_data.len() {
            let end = (offset + MAX_XFER).min(request.out_data.len());
            let reply = self
                .socket
                .bulk_out(
                    request.endpoint as u8,
                    &request.out_data[offset..end],
                    timeout,
                )
                .map_err(|error| self.transfer_error(error, false))?;
            self.transferred.store(true, Ordering::Release);
            if !reply.ok() {
                return Err(BackendError::new(
                    map_aura_status(reply.status),
                    format!("AURA bulk-OUT status 0x{:04x}", reply.status),
                ));
            }
            offset = end;
        }
        Ok(UrbCompletion::success(Vec::new()))
    }
}

impl UrbBackend for AuraBackend {
    fn device(&self) -> Result<ExportedDevice, BackendError> {
        Ok(self.exported.clone())
    }

    fn submit(&self, request: &UrbRequest) -> Result<UrbCompletion, BackendError> {
        let timeout = self.transfer_timeout;
        if request.endpoint == 0 {
            self.submit_control(request, timeout)
        } else if request.direction == direction::IN {
            self.submit_bulk_in(request, timeout)
        } else {
            self.submit_bulk_out(request, timeout)
        }
    }
}

struct DescriptorMetadata {
    vendor_id: u16,
    product_id: u16,
    bcd_device: u16,
    device_class: u8,
    device_subclass: u8,
    device_protocol: u8,
    num_configurations: u8,
    configuration_value: u8,
    interfaces: Vec<UsbInterface>,
}

fn parse_descriptors(
    device: &[u8],
    configuration: &[u8],
) -> Result<DescriptorMetadata, BackendError> {
    if device.len() < 18 || device[0] != 18 || device[1] != 1 {
        return Err(BackendError::new(
            errno::EIO,
            "invalid USB device descriptor".to_string(),
        ));
    }
    if configuration.len() < 9 || configuration[0] != 9 || configuration[1] != 2 {
        return Err(BackendError::new(
            errno::EIO,
            "invalid USB configuration descriptor".to_string(),
        ));
    }
    let interface_count = configuration[4] as usize;
    let mut interfaces = Vec::with_capacity(interface_count);
    let mut offset = 9usize;
    while offset + 2 <= configuration.len() && interfaces.len() < interface_count {
        let length = configuration[offset] as usize;
        let descriptor_type = configuration[offset + 1];
        if length < 2 {
            return Err(BackendError::new(
                errno::EIO,
                "invalid USB descriptor length".to_string(),
            ));
        }
        if descriptor_type == 4 && length >= 9 {
            interfaces.push(UsbInterface::new(
                configuration[offset + 5],
                configuration[offset + 6],
                configuration[offset + 7],
            ));
        }
        offset += length;
    }
    if interfaces.len() != interface_count {
        return Err(BackendError::new(
            errno::EIO,
            format!(
                "configuration descriptor contains {} of {interface_count} interfaces",
                interfaces.len()
            ),
        ));
    }
    Ok(DescriptorMetadata {
        vendor_id: u16::from_le_bytes([device[8], device[9]]),
        product_id: u16::from_le_bytes([device[10], device[11]]),
        bcd_device: u16::from_le_bytes([device[12], device[13]]),
        device_class: device[4],
        device_subclass: device[5],
        device_protocol: device[6],
        num_configurations: device[17].max(1),
        configuration_value: configuration[5],
        interfaces,
    })
}
fn connect_response_is_success(values: &std::collections::BTreeMap<String, String>) -> bool {
    match values.get("NewStatus") {
        None => true,
        Some(status) => status.trim() == "1",
    }
}

fn map_aura_status(status: u16) -> i32 {
    if status == aura_status::OK {
        0
    } else if status == aura_status::USB_CALL_FAILED {
        errno::EIO
    } else if (status & 0xff00) == aura_status::BOX_REFUSAL_PREFIX {
        errno::EPIPE
    } else {
        errno::EIO
    }
}

fn transfer_error(error: AuraError, control: bool) -> BackendError {
    match error {
        AuraError::Timeout { .. } if control => {
            BackendError::new(errno::ENODEV, "AURA control timeout".to_string())
        }
        AuraError::Timeout { .. } => {
            BackendError::new(errno::ETIMEDOUT, "AURA bulk timeout".to_string())
        }
        AuraError::Closed => BackendError::new(errno::ENODEV, "AURA session closed".to_string()),
        AuraError::Io(message) => {
            BackendError::new(errno::ENODEV, format!("AURA session I/O: {message}"))
        }
        AuraError::Protocol(message) => {
            BackendError::new(errno::EIO, format!("AURA protocol: {message}"))
        }
    }
}
pub fn data_address(config: &AuraBackendConfig) -> SocketAddr {
    SocketAddr::new(config.box_address.ip(), config.data_port)
}
pub fn data_address_from_ip(ip: IpAddr, port: u16) -> SocketAddr {
    SocketAddr::new(ip, port)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::errno;
    use aura_proto::framing::op;
    use aura_proto::mock::DEVICE_DESC;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn config_descriptor() -> Vec<u8> {
        let mut bytes = vec![
            9, 2, 39, 0, 1, 1, 0xc0, 5, 0, // configuration header
            9, 4, 0, 0, 2, 0xff, 0x50, 0, 0, // interface 0
            7, 5, 0x81, 0x02, 0x00, 0x02, 0, // endpoint IN
            7, 5, 0x02, 0x02, 0x00, 0x02, 0, // endpoint OUT
        ];
        let total_length = bytes.len() as u16;
        bytes[2..4].copy_from_slice(&total_length.to_le_bytes());
        bytes
    }

    fn test_export() -> ExportedDevice {
        ExportedDevice {
            device: UsbDevice::new(
                "/sys/devices/platform/vhci_hcd.0/usb1/1-1",
                "1-1",
                1,
                2,
                3,
                0x04a9,
                0x1904,
                0x0603,
                0xff,
                0x50,
                0,
                1,
                1,
                1,
            )
            .expect("device"),
            interfaces: vec![UsbInterface::new(0xff, 0x50, 0)],
        }
    }

    fn read_frame(stream: &mut std::net::TcpStream) -> Vec<u8> {
        let mut length = [0u8; 2];
        stream.read_exact(&mut length).expect("length");
        let total = u16::from_le_bytes(length) as usize;
        let mut frame = length.to_vec();
        frame.resize(total, 0);
        stream.read_exact(&mut frame[2..]).expect("body");
        frame
    }

    fn reply(corr: u16, status: u16, payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::with_capacity(9 + payload.len());
        frame.extend_from_slice(&((9 + payload.len()) as u16).to_le_bytes());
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
        frame.extend_from_slice(&(op::START | 0x8000).to_le_bytes());
        frame.extend_from_slice(&corr.to_le_bytes());
        frame.extend_from_slice(&status.to_le_bytes());
        frame
    }

    fn connected_backend() -> (AuraBackend, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let client = std::net::TcpStream::connect(address).expect("connect");
        let socket = AuraSocket::from_stream(client).expect("socket");
        let backend = AuraBackend {
            socket: Arc::new(socket),
            exported: test_export(),
            transfer_timeout: Duration::from_secs(3),
            transferred: AtomicBool::new(false),
            session_lost_notified: AtomicBool::new(false),
            on_session_lost: None,
        };
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            loop {
                let frame = read_frame(&mut stream);
                let corr = u16::from_le_bytes([frame[4], frame[5]]);
                let opcode = u16::from_le_bytes([frame[2], frame[3]]);
                if opcode == op::SET_CONFIG {
                    stream.write_all(&reply(corr, 0, &[])).expect("reply");
                    return;
                }
                stream.write_all(&reply(corr, 0, &[])).expect("reply");
            }
        });
        (backend, server)
    }

    #[test]
    fn lifecycle_start_and_set_config_use_simple_replies() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let client = std::net::TcpStream::connect(address).expect("connect");
        let socket = AuraSocket::from_stream(client).expect("socket");
        let backend = AuraBackend {
            socket: Arc::new(socket),
            exported: test_export(),
            transfer_timeout: Duration::from_secs(1),
            transferred: AtomicBool::new(false),
            session_lost_notified: AtomicBool::new(false),
            on_session_lost: None,
        };
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let start = read_frame(&mut stream);
            assert_eq!(u16::from_le_bytes([start[2], start[3]]), op::START);
            let corr = u16::from_le_bytes([start[4], start[5]]);
            stream
                .write_all(&simple_reply(corr, 0))
                .expect("start reply");
            let config = read_frame(&mut stream);
            assert_eq!(u16::from_le_bytes([config[2], config[3]]), op::SET_CONFIG);
            assert_eq!(config[8], 1);
            let corr = u16::from_le_bytes([config[4], config[5]]);
            stream
                .write_all(&simple_reply(corr, 0))
                .expect("config reply");
        });
        backend.device_start().expect("device start");
        backend.set_configuration(1).expect("set config");
        server.join().expect("server");
    }

    #[test]
    fn connect_status_uses_verified_success_semantics() {
        let mut values = std::collections::BTreeMap::new();
        assert!(connect_response_is_success(&values));
        values.insert("NewStatus".to_string(), "1".to_string());
        assert!(connect_response_is_success(&values));
        values.insert("NewStatus".to_string(), "0".to_string());
        assert!(!connect_response_is_success(&values));
    }

    #[test]
    fn descriptor_parser_extracts_identity_and_interfaces() {
        let metadata = parse_descriptors(&DEVICE_DESC, &config_descriptor()).expect("metadata");
        assert_eq!(metadata.vendor_id, 0x04a9);
        assert_eq!(metadata.product_id, 0x1904);
        assert_eq!(metadata.device_class, 0x00);
        assert_eq!(metadata.configuration_value, 1);
        assert_eq!(metadata.interfaces.len(), 1);
        assert_eq!(metadata.interfaces[0].class(), 0xff);
    }

    #[test]
    fn host_set_configuration_triggers_exactly_one_reclaim() {
        let (backend, server) = connected_backend();
        let request = UrbRequest {
            seqnum: 1,
            direction: direction::OUT,
            endpoint: 0,
            setup: [0x00, 0x09, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00],
            transfer_length: 0,
            out_data: Vec::new(),
            number_of_packets: 0,
        };
        let completion = backend.submit(&request).expect("completion");
        assert_eq!(completion.status, 0);
        server.join().expect("server");
    }

    #[test]
    fn generic_usb_failure_maps_to_eio() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let client = std::net::TcpStream::connect(address).expect("connect");
        let socket = AuraSocket::from_stream(client).expect("socket");
        let backend = AuraBackend {
            socket: Arc::new(socket),
            exported: test_export(),
            transfer_timeout: Duration::from_secs(3),
            transferred: AtomicBool::new(false),
            session_lost_notified: AtomicBool::new(false),
            on_session_lost: None,
        };
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let frame = read_frame(&mut stream);
            let corr = u16::from_le_bytes([frame[4], frame[5]]);
            stream.write_all(&reply(corr, 0x0011, &[])).expect("reply");
        });
        let request = UrbRequest {
            seqnum: 1,
            direction: direction::OUT,
            endpoint: 0,
            setup: [0x00, 0x09, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00],
            transfer_length: 0,
            out_data: Vec::new(),
            number_of_packets: 0,
        };
        let error = backend.submit(&request).expect_err("failure");
        assert_eq!(error.errno(), errno::EIO);
        server.join().expect("server");
    }

    #[test]
    fn closed_session_notifies_once() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let client = std::net::TcpStream::connect(address).expect("connect");
        let socket = AuraSocket::from_stream(client).expect("socket");
        let notifications = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let callback_notifications = Arc::clone(&notifications);
        let backend = AuraBackend {
            socket: Arc::new(socket),
            exported: test_export(),
            transfer_timeout: Duration::from_secs(1),
            transferred: AtomicBool::new(false),
            session_lost_notified: AtomicBool::new(false),
            on_session_lost: Some(Arc::new(move || {
                callback_notifications.fetch_add(1, Ordering::AcqRel);
            })),
        };
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let _ = read_frame(&mut stream);
        });
        let request = UrbRequest {
            seqnum: 1,
            direction: direction::OUT,
            endpoint: 0,
            setup: [0x00, 0x09, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00],
            transfer_length: 0,
            out_data: Vec::new(),
            number_of_packets: 0,
        };
        assert_eq!(
            backend.submit(&request).expect_err("closed").errno(),
            errno::ENODEV
        );
        assert_eq!(
            backend.submit(&request).expect_err("closed").errno(),
            errno::ENODEV
        );
        server.join().expect("server");
        assert_eq!(notifications.load(Ordering::Acquire), 1);
    }

    #[test]
    fn control_timeout_marks_session_lost_once() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let client = std::net::TcpStream::connect(address).expect("connect");
        let socket = AuraSocket::from_stream(client).expect("socket");
        let notifications = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let callback_notifications = Arc::clone(&notifications);
        let backend = AuraBackend {
            socket: Arc::new(socket),
            exported: test_export(),
            transfer_timeout: Duration::from_millis(20),
            transferred: AtomicBool::new(false),
            session_lost_notified: AtomicBool::new(false),
            on_session_lost: Some(Arc::new(move || {
                callback_notifications.fetch_add(1, Ordering::AcqRel);
            })),
        };
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let _ = read_frame(&mut stream);
            thread::sleep(Duration::from_millis(100));
        });
        let request = UrbRequest {
            seqnum: 1,
            direction: direction::IN,
            endpoint: 0,
            setup: [0x80, 0x06, 0x01, 0x00, 0x00, 0x00, 0x12, 0x00],
            transfer_length: 18,
            out_data: Vec::new(),
            number_of_packets: 0,
        };
        let error = backend.submit(&request).expect_err("control timeout");
        assert_eq!(error.errno(), errno::ENODEV);
        assert_eq!(notifications.load(Ordering::Acquire), 1);
        server.join().expect("server");
    }

    #[test]
    fn bulk_timeout_is_not_session_loss() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let client = std::net::TcpStream::connect(address).expect("connect");
        let socket = AuraSocket::from_stream(client).expect("socket");
        let backend = AuraBackend {
            socket: Arc::new(socket),
            exported: test_export(),
            transfer_timeout: Duration::from_millis(20),
            transferred: AtomicBool::new(false),
            session_lost_notified: AtomicBool::new(false),
            on_session_lost: None,
        };
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let _ = read_frame(&mut stream);
            thread::sleep(Duration::from_millis(100));
        });
        let request = UrbRequest {
            seqnum: 1,
            direction: direction::IN,
            endpoint: 0x81,
            setup: [0; 8],
            transfer_length: 4,
            out_data: Vec::new(),
            number_of_packets: 0,
        };
        let error = backend.submit(&request).expect_err("timeout");
        assert_eq!(error.errno(), errno::ETIMEDOUT);
        server.join().expect("server");
    }
}
