//! USB/IP v1.1.1 wire framing for the Linux vhci_hcd device.
pub const USBIP_VERSION: u16 = 0x0111;

/// `op` request codes.
pub mod oc {
    /// `OP_REQ_DEVLIST`
    pub const DEVLIST: u16 = 0x8005;
    /// `OP_REP_DEVLIST`
    pub const REP_DEVLIST: u16 = 0x0005;
    /// `OP_REQ_IMPORT`
    pub const IMPORT: u16 = 0x8003;
    /// `OP_REP_IMPORT`
    pub const REP_IMPORT: u16 = 0x0003;
}

/// `header_basic.command` values (a URB-level request/reply).
pub mod cmd {
    /// `CMD_SUBMIT`
    pub const SUBMIT: u32 = 0x0001;
    /// `CMD_UNLINK`
    pub const UNLINK: u32 = 0x0002;
    /// `RET_SUBMIT`
    pub const REP_SUBMIT: u32 = 0x0003;
    /// `RET_UNLINK`
    pub const REP_UNLINK: u32 = 0x0004;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OpCommon {
    /// `USBIP_VERSION`.
    version: u16,
    /// `oc::*` (request or reply code).
    code: u16,
    /// An `op_common` status/result (signed on the wire; stored `u32`).
    status: u32,
}

impl OpCommon {
    /// Build a request or reply with the given `code` and signed `status`.
    pub fn new(code: u16, status: i32) -> Self {
        Self {
            version: USBIP_VERSION,
            code,
            status: status as u32,
        }
    }

    pub fn version(&self) -> u16 {
        self.version
    }
    pub fn code(&self) -> u16 {
        self.code
    }
    pub fn status(&self) -> i32 {
        self.status as i32
    }

    pub fn to_le_bytes_be(&self) -> [u8; 8] {
        let mut b = [0u8; 8];
        b[0..2].copy_from_slice(&self.version.to_be_bytes());
        b[2..4].copy_from_slice(&self.code.to_be_bytes());
        b[4..8].copy_from_slice(&self.status.to_be_bytes());
        b
    }

    pub fn from_wire(bytes: [u8; 8]) -> Self {
        Self {
            version: u16::from_be_bytes([bytes[0], bytes[1]]),
            code: u16::from_be_bytes([bytes[2], bytes[3]]),
            status: u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        }
    }
}

/// A URB transfer header — `header_basic` (20 bytes).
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
    pub fn is_unlink(&self) -> bool {
        self.command == cmd::UNLINK
    }
    pub fn command(&self) -> u32 {
        self.command
    }
    pub fn seqnum(&self) -> u32 {
        self.seqnum
    }
    pub fn ep(&self) -> u32 {
        self.ep
    }

    /// Serialize to 20 bytes, big-endian.
    pub fn to_wire(&self) -> [u8; 20] {
        let mut b = [0u8; 20];
        b[0..4].copy_from_slice(&self.command.to_be_bytes());
        b[4..8].copy_from_slice(&self.seqnum.to_be_bytes());
        b[8..12].copy_from_slice(&self.devid.to_be_bytes());
        b[12..16].copy_from_slice(&self.direction.to_be_bytes());
        b[16..20].copy_from_slice(&self.ep.to_be_bytes());
        b
    }

    pub fn from_wire(bytes: [u8; 20]) -> Self {
        Self {
            command: u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            seqnum: u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            devid: u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            direction: u32::from_be_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
            ep: u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Submit {
    /// `transfer_flags` (bit 0 = direction, plus `USB_NO_FLAGS` etc.).
    transfer_flags: u32,
    /// For `cmd_submit`: the URB length; for `ret_submit`: the kernel status.
    len_or_status: i32,
    start_frame: i32,
    npackets: i32,
    /// `cmd_submit`: `interval`; `ret_submit`: `error_count`.
    interval_or_errs: i32,
    setup_or_pad: [u8; 8],
}

impl Submit {
    /// `cmd_submit` for an ISO/INT/BULK transfer.
    pub fn cmd(
        transfer_flags: u32,
        len: i32,
        start_frame: i32,
        npackets: i32,
        interval: i32,
        setup: [u8; 8],
    ) -> Self {
        Self {
            transfer_flags,
            len_or_status: len,
            start_frame,
            npackets,
            interval_or_errs: interval,
            setup_or_pad: setup,
        }
    }
    /// `ret_submit` — a completion. `status` is 0 (OK) or a mapped errno.
    pub fn ret(status: i32, actual_length: i32) -> Self {
        Self {
            transfer_flags: 0,
            len_or_status: actual_length,
            start_frame: 0,
            npackets: 0,
            interval_or_errs: status, // error_count slot carries status
            setup_or_pad: [0; 8],
        }
    }

    pub fn status(&self) -> i32 {
        self.interval_or_errs
    }
    pub fn actual_length(&self) -> i32 {
        self.len_or_status
    }

    pub fn to_wire(&self) -> [u8; 28] {
        let mut b = [0u8; 28];
        b[0..4].copy_from_slice(&self.transfer_flags.to_be_bytes());
        b[4..8].copy_from_slice(&self.len_or_status.to_be_bytes());
        b[8..12].copy_from_slice(&self.start_frame.to_be_bytes());
        b[12..16].copy_from_slice(&self.npackets.to_be_bytes());
        b[16..20].copy_from_slice(&self.interval_or_errs.to_be_bytes());
        b[20..28].copy_from_slice(&self.setup_or_pad);
        b
    }

    pub fn from_wire(bytes: [u8; 28]) -> Self {
        Self {
            transfer_flags: u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            len_or_status: i32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            start_frame: i32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            npackets: i32::from_be_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
            interval_or_errs: i32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
            setup_or_pad: bytes[20..28].try_into().unwrap(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn op_common_roundtrip() {
        let c = OpCommon::new(oc::REP_DEVLIST, 0);
        let w = c.to_le_bytes_be();
        assert_eq!(&w, &[0x01, 0x11, 0x00, 0x05, 0x00, 0x00, 0x00, 0x00,],); // version 0x0111 BE + code REP_DEVLIST + status 0
        let c2 = OpCommon::from_wire(w);
        assert_eq!(c, c2);
        assert_eq!(c2.code(), oc::REP_DEVLIST);
        assert_eq!(c2.status(), 0);
    }

    #[test]
    fn op_common_negative_status() {
        // a mapped errno (e.g. -ECONNRESET = -104) round-trips
        let c = OpCommon::new(oc::REP_IMPORT, -104);
        let w = c.to_le_bytes_be();
        let c2 = OpCommon::from_wire(w);
        assert_eq!(c2.status(), -104);
    }

    #[test]
    fn header_basic_roundtrip() {
        let h = HeaderBasic::new(cmd::SUBMIT, 7, 0x0021, 1, 0x81);
        let w = h.to_wire();
        assert_eq!(HeaderBasic::from_wire(w), h);
        assert_eq!(h.seqnum(), 7);
        assert_eq!(h.ep(), 0x81);
        assert!(!h.is_unlink());
    }

    #[test]
    fn unlink_header_detects() {
        let h = HeaderBasic::new(cmd::UNLINK, 42, 0x0021, 0, 0);
        assert!(h.is_unlink());
        assert_eq!(h.seqnum(), 42);
    }

    #[test]
    fn submit_cmd_roundtrip() {
        let setup = [0x01, 0x05, 0x01, 0x00, 0x00, 0x00, 0x00, 0x40];
        let c = Submit::cmd(0x0000_0001, 64, 0, 0, 0, setup);
        let w = c.to_wire();
        let c2 = Submit::from_wire(w);
        assert_eq!(c, c2);
        // setup bytes survive
        assert_eq!(c2.setup_or_pad, setup);
    }

    #[test]
    fn submit_ret_roundtrip() {
        // a -EIO completion, 16 actual bytes
        let r = Submit::ret(-5, 16);
        let w = r.to_wire();
        let r2 = Submit::from_wire(w);
        assert_eq!(r2.status(), -5);
        assert_eq!(r2.actual_length(), 16);
    }

    #[test]
    fn usbip_version_is_1_1_1() {
        assert_eq!(USBIP_VERSION, 0x0111);
    }
}
