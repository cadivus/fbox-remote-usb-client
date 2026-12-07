//! USB/IP v1.1.1 wire framing for the Linux vhci_hcd device.
pub const USBIP_VERSION: u16 = 0x0111;

/// `op_common` header length.
pub const OP_COMMON_LEN: usize = 8;
/// `usbip_header_basic` length.
pub const HEADER_BASIC_LEN: usize = 20;
/// Command-specific body length used by every Linux URB PDU.
pub const URB_BODY_LEN: usize = 28;
/// Total fixed URB PDU header length read by Linux.
pub const URB_HEADER_LEN: usize = HEADER_BASIC_LEN + URB_BODY_LEN;
/// `usbip_usb_device` length.
pub const USB_DEVICE_LEN: usize = 312;
/// Fixed bus-id length in import/export messages.
pub const BUSID_LEN: usize = 32;

/// `op` request/reply codes.
pub mod oc {
    /// `OP_REQ_DEVLIST`.
    pub const DEVLIST: u16 = 0x8005;
    /// `OP_REP_DEVLIST`.
    pub const REP_DEVLIST: u16 = 0x0005;
    /// `OP_REQ_IMPORT`.
    pub const IMPORT: u16 = 0x8003;
    /// `OP_REP_IMPORT`.
    pub const REP_IMPORT: u16 = 0x0003;
}

/// `header_basic.command` values.
pub mod cmd {
    /// `CMD_SUBMIT`.
    pub const SUBMIT: u32 = 0x0001;
    /// `CMD_UNLINK`.
    pub const UNLINK: u32 = 0x0002;
    /// `RET_SUBMIT`.
    pub const REP_SUBMIT: u32 = 0x0003;
    /// `RET_UNLINK`.
    pub const REP_UNLINK: u32 = 0x0004;
}

/// USB transfer direction values.
pub mod direction {
    /// Host to device.
    pub const OUT: u32 = 0;
    /// Device to host.
    pub const IN: u32 = 1;
}

/// `op_common` — first eight bytes of every USB/IP operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OpCommon {
    version: u16,
    code: u16,
    status: i32,
}

impl OpCommon {
    /// Build an operation header. Negative status values use two's-complement
    /// representation on the wire.
    pub fn new(code: u16, status: i32) -> Self {
        Self {
            version: USBIP_VERSION,
            code,
            status,
        }
    }

    pub fn version(&self) -> u16 {
        self.version
    }

    pub fn code(&self) -> u16 {
        self.code
    }

    pub fn status(&self) -> i32 {
        self.status
    }

    /// Serialize to eight big-endian bytes.
    pub fn to_wire(&self) -> [u8; OP_COMMON_LEN] {
        let mut bytes = [0u8; OP_COMMON_LEN];
        bytes[0..2].copy_from_slice(&self.version.to_be_bytes());
        bytes[2..4].copy_from_slice(&self.code.to_be_bytes());
        bytes[4..8].copy_from_slice(&self.status.to_be_bytes());
        bytes
    }

    /// Parse eight wire bytes.
    pub fn from_wire(bytes: [u8; OP_COMMON_LEN]) -> Self {
        Self {
            version: u16::from_be_bytes([bytes[0], bytes[1]]),
            code: u16::from_be_bytes([bytes[2], bytes[3]]),
            status: i32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        }
    }
}

/// Common URB header: command, sequence, device, direction, and endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HeaderBasic {
    command: u32,
    seqnum: u32,
    devid: u32,
    direction: u32,
    ep: u32,
}

impl HeaderBasic {
    pub fn new(command: u32, seqnum: u32, devid: u32, direction: u32, ep: u32) -> Self {
        Self {
            command,
            seqnum,
            devid,
            direction,
            ep,
        }
    }

    pub fn command(&self) -> u32 {
        self.command
    }

    pub fn seqnum(&self) -> u32 {
        self.seqnum
    }

    pub fn devid(&self) -> u32 {
        self.devid
    }

    pub fn direction(&self) -> u32 {
        self.direction
    }

    pub fn ep(&self) -> u32 {
        self.ep
    }

    pub fn is_unlink(&self) -> bool {
        self.command == cmd::UNLINK
    }

    /// Serialize to 20 big-endian bytes.
    pub fn to_wire(&self) -> [u8; HEADER_BASIC_LEN] {
        let mut bytes = [0u8; HEADER_BASIC_LEN];
        bytes[0..4].copy_from_slice(&self.command.to_be_bytes());
        bytes[4..8].copy_from_slice(&self.seqnum.to_be_bytes());
        bytes[8..12].copy_from_slice(&self.devid.to_be_bytes());
        bytes[12..16].copy_from_slice(&self.direction.to_be_bytes());
        bytes[16..20].copy_from_slice(&self.ep.to_be_bytes());
        bytes
    }

    /// Parse 20 wire bytes.
    pub fn from_wire(bytes: [u8; HEADER_BASIC_LEN]) -> Self {
        Self {
            command: u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            seqnum: u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            devid: u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            direction: u32::from_be_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
            ep: u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
        }
    }
}

/// `CMD_SUBMIT` body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SubmitCmd {
    transfer_flags: u32,
    transfer_buffer_length: i32,
    start_frame: i32,
    number_of_packets: i32,
    interval: i32,
    setup: [u8; 8],
}

impl SubmitCmd {
    pub fn new(
        transfer_flags: u32,
        transfer_buffer_length: i32,
        start_frame: i32,
        number_of_packets: i32,
        interval: i32,
        setup: [u8; 8],
    ) -> Self {
        Self {
            transfer_flags,
            transfer_buffer_length,
            start_frame,
            number_of_packets,
            interval,
            setup,
        }
    }

    pub fn transfer_flags(&self) -> u32 {
        self.transfer_flags
    }

    pub fn transfer_buffer_length(&self) -> i32 {
        self.transfer_buffer_length
    }

    pub fn number_of_packets(&self) -> i32 {
        self.number_of_packets
    }

    pub fn interval(&self) -> i32 {
        self.interval
    }

    pub fn setup(&self) -> &[u8; 8] {
        &self.setup
    }

    /// Serialize to 28 big-endian bytes.
    pub fn to_wire(&self) -> [u8; URB_BODY_LEN] {
        let mut bytes = [0u8; URB_BODY_LEN];
        bytes[0..4].copy_from_slice(&self.transfer_flags.to_be_bytes());
        bytes[4..8].copy_from_slice(&self.transfer_buffer_length.to_be_bytes());
        bytes[8..12].copy_from_slice(&self.start_frame.to_be_bytes());
        bytes[12..16].copy_from_slice(&self.number_of_packets.to_be_bytes());
        bytes[16..20].copy_from_slice(&self.interval.to_be_bytes());
        bytes[20..28].copy_from_slice(&self.setup);
        bytes
    }

    /// Parse 28 wire bytes.
    pub fn from_wire(bytes: [u8; URB_BODY_LEN]) -> Self {
        Self {
            transfer_flags: u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            transfer_buffer_length: i32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            start_frame: i32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            number_of_packets: i32::from_be_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
            interval: i32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
            setup: bytes[20..28].try_into().expect("eight-byte setup packet"),
        }
    }
}

/// `RET_SUBMIT` body: semantic fields plus eight mandatory padding bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RetSubmit {
    status: i32,
    actual_length: i32,
    start_frame: i32,
    number_of_packets: i32,
    error_count: i32,
    padding: [u8; 8],
}

impl RetSubmit {
    pub fn new(status: i32, actual_length: i32) -> Self {
        Self {
            status,
            actual_length,
            start_frame: 0,
            number_of_packets: 0,
            error_count: 0,
            padding: [0; 8],
        }
    }

    pub fn status(&self) -> i32 {
        self.status
    }

    pub fn actual_length(&self) -> i32 {
        self.actual_length
    }

    pub fn number_of_packets(&self) -> i32 {
        self.number_of_packets
    }

    pub fn error_count(&self) -> i32 {
        self.error_count
    }

    /// Serialize to 28 big-endian bytes. Linux expects all padding to be zero.
    pub fn to_wire(&self) -> [u8; URB_BODY_LEN] {
        let mut bytes = [0u8; URB_BODY_LEN];
        bytes[0..4].copy_from_slice(&self.status.to_be_bytes());
        bytes[4..8].copy_from_slice(&self.actual_length.to_be_bytes());
        bytes[8..12].copy_from_slice(&self.start_frame.to_be_bytes());
        bytes[12..16].copy_from_slice(&self.number_of_packets.to_be_bytes());
        bytes[16..20].copy_from_slice(&self.error_count.to_be_bytes());
        bytes[20..28].copy_from_slice(&self.padding);
        bytes
    }

    /// Parse 28 wire bytes.
    pub fn from_wire(bytes: [u8; URB_BODY_LEN]) -> Self {
        Self {
            status: i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            actual_length: i32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            start_frame: i32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            number_of_packets: i32::from_be_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
            error_count: i32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
            padding: bytes[20..28].try_into().expect("eight-byte padding"),
        }
    }
}

/// `CMD_UNLINK` body: target sequence plus 24 padding bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UnlinkCmd {
    unlink_seqnum: u32,
    padding: [u8; 24],
}

impl UnlinkCmd {
    pub fn new(unlink_seqnum: u32) -> Self {
        Self {
            unlink_seqnum,
            padding: [0; 24],
        }
    }

    pub fn unlink_seqnum(&self) -> u32 {
        self.unlink_seqnum
    }

    pub fn to_wire(&self) -> [u8; URB_BODY_LEN] {
        let mut bytes = [0u8; URB_BODY_LEN];
        bytes[0..4].copy_from_slice(&self.unlink_seqnum.to_be_bytes());
        bytes[4..28].copy_from_slice(&self.padding);
        bytes
    }

    pub fn from_wire(bytes: [u8; URB_BODY_LEN]) -> Self {
        Self {
            unlink_seqnum: u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            padding: bytes[4..28].try_into().expect("24-byte padding"),
        }
    }
}

/// `RET_UNLINK` body: status plus 24 padding bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RetUnlink {
    status: i32,
    padding: [u8; 24],
}

impl RetUnlink {
    pub fn new(status: i32) -> Self {
        Self {
            status,
            padding: [0; 24],
        }
    }

    pub fn status(&self) -> i32 {
        self.status
    }

    pub fn to_wire(&self) -> [u8; URB_BODY_LEN] {
        let mut bytes = [0u8; URB_BODY_LEN];
        bytes[0..4].copy_from_slice(&self.status.to_be_bytes());
        bytes[4..28].copy_from_slice(&self.padding);
        bytes
    }

    pub fn from_wire(bytes: [u8; URB_BODY_LEN]) -> Self {
        Self {
            status: i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            padding: bytes[4..28].try_into().expect("24-byte padding"),
        }
    }
}

/// `usbip_usb_interface` entry included in a device-list reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UsbInterface {
    class: u8,
    subclass: u8,
    protocol: u8,
}

impl UsbInterface {
    pub fn new(class: u8, subclass: u8, protocol: u8) -> Self {
        Self {
            class,
            subclass,
            protocol,
        }
    }

    pub fn class(&self) -> u8 {
        self.class
    }

    pub fn subclass(&self) -> u8 {
        self.subclass
    }

    pub fn protocol(&self) -> u8 {
        self.protocol
    }

    /// Serialize to four bytes: class, subclass, protocol, zero padding.
    pub fn to_wire(&self) -> [u8; 4] {
        [self.class, self.subclass, self.protocol, 0]
    }
}

/// `usbip_usb_device` export descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbDevice {
    path: [u8; 256],
    busid: [u8; BUSID_LEN],
    busnum: u32,
    devnum: u32,
    speed: u32,
    id_vendor: u16,
    id_product: u16,
    bcd_device: u16,
    device_class: u8,
    device_subclass: u8,
    device_protocol: u8,
    configuration_value: u8,
    num_configurations: u8,
    num_interfaces: u8,
}

impl UsbDevice {
    /// Build an export descriptor. `busid` must fit in 31 bytes plus NUL.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        path: &str,
        busid: &str,
        busnum: u32,
        devnum: u32,
        speed: u32,
        id_vendor: u16,
        id_product: u16,
        bcd_device: u16,
        device_class: u8,
        device_subclass: u8,
        device_protocol: u8,
        configuration_value: u8,
        num_configurations: u8,
        num_interfaces: u8,
    ) -> Result<Self, &'static str> {
        let path_bytes = path.as_bytes();
        let busid_bytes = busid.as_bytes();
        if path_bytes.len() >= 256 {
            return Err("USB/IP device path exceeds 255 bytes");
        }
        if busid_bytes.len() >= BUSID_LEN {
            return Err("USB/IP bus id exceeds 31 bytes");
        }
        let mut path_array = [0u8; 256];
        path_array[..path_bytes.len()].copy_from_slice(path_bytes);
        let mut busid_array = [0u8; BUSID_LEN];
        busid_array[..busid_bytes.len()].copy_from_slice(busid_bytes);
        Ok(Self {
            path: path_array,
            busid: busid_array,
            busnum,
            devnum,
            speed,
            id_vendor,
            id_product,
            bcd_device,
            device_class,
            device_subclass,
            device_protocol,
            configuration_value,
            num_configurations,
            num_interfaces,
        })
    }

    pub fn busid(&self) -> &str {
        std::str::from_utf8(&self.busid)
            .unwrap_or("")
            .trim_end_matches('\0')
    }

    pub fn busnum(&self) -> u32 {
        self.busnum
    }

    pub fn devnum(&self) -> u32 {
        self.devnum
    }

    pub fn speed(&self) -> u32 {
        self.speed
    }

    pub fn id_vendor(&self) -> u16 {
        self.id_vendor
    }

    pub fn id_product(&self) -> u16 {
        self.id_product
    }

    pub fn bcd_device(&self) -> u16 {
        self.bcd_device
    }

    pub fn device_class(&self) -> u8 {
        self.device_class
    }

    pub fn device_subclass(&self) -> u8 {
        self.device_subclass
    }

    pub fn device_protocol(&self) -> u8 {
        self.device_protocol
    }

    pub fn configuration_value(&self) -> u8 {
        self.configuration_value
    }

    pub fn num_configurations(&self) -> u8 {
        self.num_configurations
    }

    pub fn num_interfaces(&self) -> u8 {
        self.num_interfaces
    }

    /// Linux USB/IP device identifier: `(busnum << 16) | devnum`.
    pub fn devid(&self) -> u32 {
        (self.busnum << 16) | self.devnum
    }

    /// Serialize to exactly 312 big-endian bytes.
    pub fn to_wire(&self) -> [u8; USB_DEVICE_LEN] {
        let mut bytes = [0u8; USB_DEVICE_LEN];
        bytes[0..256].copy_from_slice(&self.path);
        bytes[256..288].copy_from_slice(&self.busid);
        bytes[288..292].copy_from_slice(&self.busnum.to_be_bytes());
        bytes[292..296].copy_from_slice(&self.devnum.to_be_bytes());
        bytes[296..300].copy_from_slice(&self.speed.to_be_bytes());
        bytes[300..302].copy_from_slice(&self.id_vendor.to_be_bytes());
        bytes[302..304].copy_from_slice(&self.id_product.to_be_bytes());
        bytes[304..306].copy_from_slice(&self.bcd_device.to_be_bytes());
        bytes[306] = self.device_class;
        bytes[307] = self.device_subclass;
        bytes[308] = self.device_protocol;
        bytes[309] = self.configuration_value;
        bytes[310] = self.num_configurations;
        bytes[311] = self.num_interfaces;
        bytes
    }

    /// Parse exactly 312 wire bytes.
    pub fn from_wire(bytes: [u8; USB_DEVICE_LEN]) -> Self {
        let mut path = [0u8; 256];
        path.copy_from_slice(&bytes[0..256]);
        let mut busid = [0u8; BUSID_LEN];
        busid.copy_from_slice(&bytes[256..288]);
        Self {
            path,
            busid,
            busnum: u32::from_be_bytes([bytes[288], bytes[289], bytes[290], bytes[291]]),
            devnum: u32::from_be_bytes([bytes[292], bytes[293], bytes[294], bytes[295]]),
            speed: u32::from_be_bytes([bytes[296], bytes[297], bytes[298], bytes[299]]),
            id_vendor: u16::from_be_bytes([bytes[300], bytes[301]]),
            id_product: u16::from_be_bytes([bytes[302], bytes[303]]),
            bcd_device: u16::from_be_bytes([bytes[304], bytes[305]]),
            device_class: bytes[306],
            device_subclass: bytes[307],
            device_protocol: bytes[308],
            configuration_value: bytes[309],
            num_configurations: bytes[310],
            num_interfaces: bytes[311],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn op_common_roundtrip_and_wire_layout() {
        let common = OpCommon::new(oc::REP_DEVLIST, 0);
        let wire = common.to_wire();
        assert_eq!(wire, [0x01, 0x11, 0x00, 0x05, 0, 0, 0, 0]);
        assert_eq!(OpCommon::from_wire(wire), common);
    }

    #[test]
    fn op_common_negative_status_uses_twos_complement() {
        let common = OpCommon::new(oc::REP_IMPORT, -104);
        let wire = common.to_wire();
        assert_eq!(&wire[4..], &[0xff, 0xff, 0xff, 0x98]);
        assert_eq!(OpCommon::from_wire(wire).status(), -104);
    }

    #[test]
    fn header_basic_roundtrip_and_offsets() {
        let header = HeaderBasic::new(cmd::SUBMIT, 7, 0x0021, direction::IN, 0x81);
        let wire = header.to_wire();
        assert_eq!(&wire[0..4], &cmd::SUBMIT.to_be_bytes());
        assert_eq!(&wire[4..8], &7u32.to_be_bytes());
        assert_eq!(&wire[8..12], &0x0021u32.to_be_bytes());
        assert_eq!(&wire[12..16], &direction::IN.to_be_bytes());
        assert_eq!(&wire[16..20], &0x81u32.to_be_bytes());
        assert_eq!(HeaderBasic::from_wire(wire), header);
        assert!(!header.is_unlink());
    }

    #[test]
    fn unlink_header_detects() {
        let header = HeaderBasic::new(cmd::UNLINK, 42, 0x0021, direction::OUT, 0);
        assert!(header.is_unlink());
        assert_eq!(header.seqnum(), 42);
    }

    #[test]
    fn submit_command_roundtrip_and_offsets() {
        let setup = [0x01, 0x05, 0x01, 0x00, 0x00, 0x00, 0x00, 0x40];
        let command = SubmitCmd::new(1, 64, 0, 0, 0, setup);
        let wire = command.to_wire();
        assert_eq!(wire.len(), URB_BODY_LEN);
        assert_eq!(&wire[0..4], &1u32.to_be_bytes());
        assert_eq!(&wire[4..8], &64i32.to_be_bytes());
        assert_eq!(&wire[20..28], &setup);
        assert_eq!(SubmitCmd::from_wire(wire), command);
    }

    #[test]
    fn submit_completion_uses_linux_field_offsets() {
        let completion = RetSubmit::new(-5, 16);
        let wire = completion.to_wire();
        assert_eq!(wire.len(), URB_BODY_LEN);
        assert_eq!(&wire[0..4], &(-5i32).to_be_bytes());
        assert_eq!(&wire[4..8], &16i32.to_be_bytes());
        assert_eq!(&wire[20..28], &[0; 8]);
        let parsed = RetSubmit::from_wire(wire);
        assert_eq!(parsed.status(), -5);
        assert_eq!(parsed.actual_length(), 16);
    }

    #[test]
    fn unlink_bodies_use_required_padding() {
        let request = UnlinkCmd::new(77);
        let wire = request.to_wire();
        assert_eq!(&wire[0..4], &77u32.to_be_bytes());
        assert_eq!(&wire[4..28], &[0; 24]);
        assert_eq!(UnlinkCmd::from_wire(wire).unlink_seqnum(), 77);

        let reply = RetUnlink::new(-104);
        let wire = reply.to_wire();
        assert_eq!(&wire[0..4], &(-104i32).to_be_bytes());
        assert_eq!(&wire[4..28], &[0; 24]);
        assert_eq!(RetUnlink::from_wire(wire).status(), -104);
    }

    #[test]
    fn usb_interface_has_zero_padding() {
        let interface = UsbInterface::new(0xff, 0x50, 0x01);
        assert_eq!(interface.to_wire(), [0xff, 0x50, 0x01, 0]);
    }

    #[test]
    fn usb_device_roundtrip_and_offsets() {
        let device = UsbDevice::new(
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
        .expect("device descriptor");
        let wire = device.to_wire();
        assert_eq!(wire.len(), USB_DEVICE_LEN);
        assert_eq!(&wire[288..292], &1u32.to_be_bytes());
        assert_eq!(&wire[292..296], &2u32.to_be_bytes());
        assert_eq!(&wire[296..300], &3u32.to_be_bytes());
        assert_eq!(&wire[300..302], &0x04a9u16.to_be_bytes());
        assert_eq!(&wire[302..304], &0x1904u16.to_be_bytes());
        assert_eq!(wire[306], 0xff);
        assert_eq!(device.devid(), 0x0001_0002);
        assert_eq!(UsbDevice::from_wire(wire), device);
    }

    #[test]
    fn usb_device_rejects_oversized_strings() {
        let long_path = "x".repeat(256);
        assert!(UsbDevice::new(&long_path, "1-1", 1, 2, 3, 1, 2, 3, 0, 0, 0, 1, 1, 1).is_err());
        assert!(UsbDevice::new(
            "/dev/path",
            "12345678901234567890123456789012",
            1,
            2,
            3,
            1,
            2,
            3,
            0,
            0,
            0,
            1,
            1,
            1
        )
        .is_err());
    }

    #[test]
    fn fixed_sizes_match_linux() {
        assert_eq!(OP_COMMON_LEN, 8);
        assert_eq!(HEADER_BASIC_LEN, 20);
        assert_eq!(URB_BODY_LEN, 28);
        assert_eq!(URB_HEADER_LEN, 48);
        assert_eq!(USB_DEVICE_LEN, 312);
        assert_eq!(USBIP_VERSION, 0x0111);
    }
}
