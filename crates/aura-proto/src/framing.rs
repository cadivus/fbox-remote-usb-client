//! Byte-level framing and the request and status codes.
use std::io;
pub mod op {
    pub const CLAIM: u16 = 0x0300;
    pub const START: u16 = 0x0304;
    pub const SET_CONFIG: u16 = 0x0305;
    pub const SET_IFACE: u16 = 0x0306;
    /// NOOP — does not arm the node.
    pub const NOOP: u16 = 0x03ff;
    /// USB control transfer.
    pub const CONTROL: u16 = 0x0401;
    /// USB bulk OUT (host -> device).
    pub const BULK_OUT: u16 = 0x0402;
    /// USB bulk IN (device -> host).
    pub const BULK_IN: u16 = 0x0403;
}

/// Reply status codes.
pub mod status {
    /// OK.
    pub const OK: u16 = 0x0000;
    pub const USB_CALL_FAILED: u16 = 0x0011;
    pub const BOX_REFUSAL_PREFIX: u16 = 0x1000;
}

/// `enum usb_device_speed` as the box/vhci negotiate them.
pub struct Speed(pub u32);
impl Speed {
    /// Low-speed (1.5 Mbit/s).
    pub const LOW: u32 = 1;
    /// Full-speed (12 Mbit/s).
    pub const FULL: u32 = 2;
    /// High-speed (480 Mbit/s) — the test device is high-speed.
    pub const HIGH: u32 = 3;
}
pub const MAX_XFER: usize = 0x2000;
pub fn claim_frame() -> [u8; 10] {
    [0x0a, 0x00, 0x00, 0x03, 0xff, 0xff, 0x00, 0x00, 0x01, 0x01]
}
pub fn start_frame(corr: u16) -> [u8; 9] {
    let mut b = [0u8; 9];
    b[0..2].copy_from_slice(&9u16.to_le_bytes());
    b[2..4].copy_from_slice(&op::START.to_le_bytes());
    b[4..6].copy_from_slice(&corr.to_le_bytes());
    b[6..8].copy_from_slice(&0u16.to_le_bytes()); // reserved
    b[8] = 0;
    b
}
pub fn set_config_frame(corr: u16, cfg_index: u8) -> [u8; 9] {
    let mut b = [0u8; 9];
    b[0..2].copy_from_slice(&9u16.to_le_bytes());
    b[2..4].copy_from_slice(&op::SET_CONFIG.to_le_bytes());
    b[4..6].copy_from_slice(&corr.to_le_bytes());
    b[6..8].copy_from_slice(&0u16.to_le_bytes()); // reserved
    b[8] = cfg_index;
    b
}
pub fn set_interface_frame(corr: u16, interface: u8, alternate: u8) -> [u8; 10] {
    let mut b = [0u8; 10];
    b[0..2].copy_from_slice(&10u16.to_le_bytes());
    b[2..4].copy_from_slice(&op::SET_IFACE.to_le_bytes());
    b[4..6].copy_from_slice(&corr.to_le_bytes());
    b[6..8].copy_from_slice(&0u16.to_le_bytes()); // reserved
    b[8] = interface;
    b[9] = alternate;
    b
}
pub fn control_frame(
    corr: u16,
    bm: u8,
    req: u8,
    w_value: u16,
    w_index: u16,
    w_length: u16,
    out: &[u8],
) -> Vec<u8> {
    let total = (17 + out.len()) as u16;
    let mut b = Vec::with_capacity(17 + out.len());
    b.extend_from_slice(&total.to_le_bytes());
    b.extend_from_slice(&op::CONTROL.to_le_bytes());
    b.extend_from_slice(&corr.to_le_bytes());
    b.extend_from_slice(&0u16.to_le_bytes()); // reserved
    b.push(0); // ep
    b.push(bm);
    b.push(req);
    b.extend_from_slice(&w_value.to_le_bytes());
    b.extend_from_slice(&w_index.to_le_bytes());
    b.extend_from_slice(&w_length.to_le_bytes());
    b.extend_from_slice(out);
    b
}

/// Build a **bulk OUT** frame (opcode `0x0402`): 9-byte header + payload.
pub fn bulk_out_frame(corr: u16, ep: u8, payload: &[u8]) -> Vec<u8> {
    let total = (9 + payload.len()) as u16;
    let mut b = Vec::with_capacity(9 + payload.len());
    b.extend_from_slice(&total.to_le_bytes());
    b.extend_from_slice(&op::BULK_OUT.to_le_bytes());
    b.extend_from_slice(&corr.to_le_bytes());
    b.extend_from_slice(&0u16.to_le_bytes()); // reserved
    b.push(ep & 0x7f);
    b.extend_from_slice(payload);
    b
}
pub fn bulk_in_frame(corr: u16, ep: u8, want: u32) -> [u8; 13] {
    let mut b = [0u8; 13];
    b[0..2].copy_from_slice(&13u16.to_le_bytes());
    b[2..4].copy_from_slice(&op::BULK_IN.to_le_bytes());
    b[4..6].copy_from_slice(&corr.to_le_bytes());
    b[6..8].copy_from_slice(&0u16.to_le_bytes()); // reserved
    b[8] = ep | 0x80;
    b[9..13].copy_from_slice(&want.to_le_bytes());
    b
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub opcode: u16,
    pub corr: u16,
    pub status: u16,
    pub payload: Vec<u8>,
}

impl Reply {
    /// Successful USB reply?
    pub fn ok(&self) -> bool {
        self.status == status::OK
    }
    pub fn usb_failed(&self) -> bool {
        self.status == status::USB_CALL_FAILED
    }
    pub fn box_refused(&self) -> bool {
        self.status & 0xff00 == status::BOX_REFUSAL_PREFIX
    }
    pub fn device_descriptor(&self) -> Option<&[u8]> {
        if self.payload.len() >= 18 {
            Some(&self.payload[..18])
        } else {
            None
        }
    }
}

/// Read exactly `n` bytes, filling the buffer.
pub fn read_exact(r: &mut impl std::io::Read, buf: &mut [u8]) -> io::Result<()> {
    let mut off = 0;
    while off < buf.len() {
        let read = r.read(&mut buf[off..])?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "short read on 2066 frame",
            ));
        }
        off += read;
    }
    Ok(())
}
pub fn parse_reply(r: &mut impl std::io::Read) -> io::Result<Reply> {
    let mut length_bytes = [0u8; 2];
    read_exact(r, &mut length_bytes)?;
    let total = u16::from_le_bytes(length_bytes) as usize;
    if total < 8 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("short AURA reply length {total}"),
        ));
    }
    let mut rest = vec![0u8; total - 2];
    read_exact(r, &mut rest)?;
    let opcode = u16::from_le_bytes([rest[0], rest[1]]);
    let corr = u16::from_le_bytes([rest[2], rest[3]]);
    let status = u16::from_le_bytes([rest[4], rest[5]]);
    let payload = if total > 9 {
        rest[7..].to_vec()
    } else {
        Vec::new()
    };
    Ok(Reply {
        opcode,
        corr,
        status,
        payload,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claim_frame_is_byte_exact() {
        assert_eq!(
            claim_frame(),
            [0x0a, 0x00, 0x00, 0x03, 0xff, 0xff, 0x00, 0x00, 0x01, 0x01]
        );
        let f = claim_frame();
        assert!(u16::from_le_bytes([f[0], f[1]]) > 9);
        assert_eq!(f[9], 1);
    }

    #[test]
    fn set_config_frame_carries_index() {
        let f = set_config_frame(0x1234, 1);
        assert_eq!(&f[0..2], &9u16.to_le_bytes());
        assert_eq!(u16::from_le_bytes([f[2], f[3]]), op::SET_CONFIG);
        assert_eq!(u16::from_le_bytes([f[4], f[5]]), 0x1234);
        assert_eq!(f[8], 1); // frame[8] = config index
    }

    #[test]
    fn start_frame_shape() {
        let f = start_frame(7);
        assert_eq!(f.len(), 9);
        assert_eq!(u16::from_le_bytes([f[2], f[3]]), op::START);
    }

    #[test]
    fn set_interface_frame_carries_interface_and_alternate() {
        let f = set_interface_frame(9, 2, 1);
        assert_eq!(f.len(), 10);
        assert_eq!(&f[0..2], &10u16.to_le_bytes());
        assert_eq!(u16::from_le_bytes([f[2], f[3]]), op::SET_IFACE);
        assert_eq!(u16::from_le_bytes([f[4], f[5]]), 9);
        assert_eq!(f[8], 2);
        assert_eq!(f[9], 1);
    }

    #[test]
    fn control_frame_header_is_17_bytes() {
        // GET_DESCRIPTOR(device, len 18): bm=0x80, bReq=0x06, wValue=0x0100.
        let f = control_frame(0x0042, 0x80, 0x06, 0x0100, 0, 18, &[]);
        assert_eq!(f.len(), 17);
        assert_eq!(&f[0..2], &17u16.to_le_bytes());
        assert_eq!(u16::from_le_bytes([f[2], f[3]]), op::CONTROL);
        assert_eq!(f[8], 0); // ep
        assert_eq!(f[9], 0x80); // bm
        assert_eq!(f[10], 0x06);
        assert_eq!(u16::from_le_bytes([f[11], f[12]]), 0x0100); // wValue
        assert_eq!(u16::from_le_bytes([f[15], f[16]]), 18);
    }

    #[test]
    fn control_frame_data_stage_grows_total() {
        let out = [0xaa, 0xbb, 0xcc];
        let f = control_frame(1, 0x00, 0x09, 0x0100, 0, out.len() as u16, &out);
        assert_eq!(f.len(), 17 + 3);
        assert_eq!(&f[0..2], &((17 + 3) as u16).to_le_bytes());
        assert_eq!(&f[17..], &out);
    }

    #[test]
    fn bulk_in_frame_shape() {
        let f = bulk_in_frame(0xdead, 0x01, 0x2000);
        assert_eq!(&f[0..2], &(13u16).to_le_bytes());
        assert_eq!(u16::from_le_bytes([f[2], f[3]]), op::BULK_IN);
        assert_eq!(f[8], 0x81);
        assert_eq!(u32::from_le_bytes([f[9], f[10], f[11], f[12]]), 0x2000);
    }

    #[test]
    fn bulk_out_total_includes_payload() {
        let f = bulk_out_frame(5, 0x02, &vec![0x8c; 512]);
        assert_eq!(f.len(), 9 + 512);
        assert_eq!(&f[0..2], &((9 + 512) as u16).to_le_bytes());
        assert_eq!(f[8], 0x02);
        assert_eq!(&f[9..], &vec![0x8c; 512]);
    }

    #[test]
    fn device_descriptor_extracts_first_18() {
        let mut r = Reply {
            opcode: op::CLAIM | 0x8000,
            corr: 0xffff,
            status: status::OK,
            payload: vec![0u8; 27],
        };
        r.payload[0] = 0x12; // bLength
        r.payload[1] = 0x01; // bDescriptorType
        assert_eq!(r.device_descriptor(), Some(&r.payload[..18]));
    }

    #[test]
    fn parse_reply_ok_and_failed() {
        // status OK, payload 3 bytes
        let mut buf = Vec::new();
        buf.extend_from_slice(&12u16.to_le_bytes()); // total
        buf.extend_from_slice(&0x8401u16.to_le_bytes());
        buf.extend_from_slice(&0x0042u16.to_le_bytes());
        buf.extend_from_slice(&0x0000u16.to_le_bytes()); // status OK
        buf.push(0); // ep
        buf.extend_from_slice(&[1, 2, 3]); // payload total-9 = 3
        let r = parse_reply(&mut std::io::Cursor::new(buf)).expect("parse");
        assert!(r.ok());
        assert!(!r.usb_failed());
        assert_eq!(r.payload, vec![1, 2, 3]);
        let mut buf2 = Vec::new();
        buf2.extend_from_slice(&9u16.to_le_bytes());
        buf2.extend_from_slice(&0x8401u16.to_le_bytes());
        buf2.extend_from_slice(&1u16.to_le_bytes());
        buf2.extend_from_slice(&0x0011u16.to_le_bytes());
        buf2.push(0);
        let r2 = parse_reply(&mut std::io::Cursor::new(buf2)).expect("parse");
        assert!(r2.usb_failed());
        assert!(!r2.ok());
    }

    #[test]
    fn parse_simple_reply_without_endpoint_byte() {
        let bytes = [0x08, 0x00, 0x03, 0x83, 0x05, 0x00, 0x00, 0x00];
        let reply = parse_reply(&mut std::io::Cursor::new(bytes)).expect("parse");
        assert_eq!(reply.opcode, 0x8303);
        assert_eq!(reply.corr, 5);
        assert!(reply.ok());
        assert!(reply.payload.is_empty());
    }

    #[test]
    fn parse_reply_box_refusal() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&9u16.to_le_bytes());
        buf.extend_from_slice(&0x8401u16.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&0x1011u16.to_le_bytes());
        buf.push(0);
        let r = parse_reply(&mut std::io::Cursor::new(buf)).expect("parse");
        assert!(r.box_refused());
    }

    #[test]
    #[should_panic]
    fn parse_reply_short_is_error() {
        parse_reply(&mut std::io::Cursor::new(vec![1, 2, 3])).unwrap();
    }

    #[test]
    fn reply_opcode_has_reply_bit() {
        assert_eq!(0x0401 | 0x8000, 0x8401);
    }
}
