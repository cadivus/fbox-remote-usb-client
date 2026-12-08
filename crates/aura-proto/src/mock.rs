//! In-memory mock of the control-session backend, for tests.
use crate::framing::{self, op};
pub const DEVICE_DESC: [u8; 18] = [
    0x12, 0x01, 0x10, 0x02, 0x00, 0x00, 0x40, 0x04, 0xa9, 0x04, 0x04, 0x19, 0x00, 0x01, 0x03, 0x26,
    0xff, 0x42,
];
#[derive(Debug, Clone, Default)]
pub struct MockBox {
    /// How many control replies have been produced.
    pub control_replies: u32,
    /// How many bulk-IN replies have been produced.
    pub bulk_in_replies: u32,
}

impl MockBox {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn claim_event() -> Vec<u8> {
        let mut b = Vec::with_capacity(36);
        b.extend_from_slice(&36u16.to_le_bytes());
        b.extend_from_slice(&0x8300u16.to_le_bytes()); // opcode | 0x8000
        b.extend_from_slice(&0xffffu16.to_le_bytes()); // corr
        b.extend_from_slice(&0u16.to_le_bytes()); // status OK
        b.push(0x01); // ep / sub-50bc flag
        b.extend_from_slice(&DEVICE_DESC); // 18 bytes
        b.extend_from_slice(&[0x00, 0x00, 0x00, 0x00, 0x20, 0xf8, 0x0f, 0x00, 0x00]);
        b
    }

    /// Handle one request frame and produce a reply. Returns `None` for an
    // opcode the mock does not model.
    pub fn handle(&mut self, req: &[u8]) -> Option<Vec<u8>> {
        if req.len() < 8 {
            return None;
        }
        let opcode = u16::from_le_bytes([req[2], req[3]]);
        let corr = u16::from_le_bytes([req[4], req[5]]);

        match opcode {
            op::CLAIM => Some(Self::claim_event()),
            op::START => Some(Self::simple_reply(corr)),
            op::SET_CONFIG => Some(Self::simple_reply(corr)),
            op::NOOP => Some(Self::simple_reply(corr)),
            op::CONTROL => {
                self.control_replies += 1;
                let bm = req.get(9).copied().unwrap_or(0);
                let b_req = req.get(10).copied().unwrap_or(0);
                let w_value = (req.len() >= 13).then(|| u16::from_le_bytes([req[11], req[12]]));
                let payload = if bm & 0x80 != 0 && b_req == 0x06 && w_value == Some(0x0100) {
                    DEVICE_DESC.to_vec()
                } else {
                    vec![0u8; 0]
                };
                Some(Self::reply(corr, &payload))
            }
            op::BULK_IN => {
                self.bulk_in_replies += 1;
                let ep = req.get(8).copied().unwrap_or(0);
                let mut out = [0x55u8; 256];
                for (i, b) in out.iter_mut().enumerate() {
                    *b = (0x55u8).wrapping_add(i as u8).wrapping_add(ep);
                }
                Some(Self::reply(corr, &out))
            }
            op::BULK_OUT => Some(Self::reply(corr, &[])),
            _ => None,
        }
    }
    fn simple_reply(corr: u16) -> Vec<u8> {
        let mut frame = Vec::with_capacity(8);
        frame.extend_from_slice(&8u16.to_le_bytes());
        frame.extend_from_slice(&0x8303u16.to_le_bytes());
        frame.extend_from_slice(&corr.to_le_bytes());
        frame.extend_from_slice(&0u16.to_le_bytes());
        frame
    }

    /// A generic `ST_OK` reply with `total = 9 + payload.len()`.
    fn reply(corr: u16, payload: &[u8]) -> Vec<u8> {
        let total = (9 + payload.len()) as u16;
        let mut b = Vec::with_capacity(9 + payload.len());
        b.extend_from_slice(&total.to_le_bytes());
        b.extend_from_slice(&(op::CONTROL | 0x8000).to_le_bytes());
        b.extend_from_slice(&corr.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes()); // status OK
        b.push(0); // ep
        b.extend_from_slice(payload);
        b
    }

    /// Round-trip one request through the mock and parse the reply back.
    pub fn roundtrip(&mut self, req: &[u8]) -> Option<framing::Reply> {
        let wire = self.handle(req)?;
        framing::parse_reply(&mut std::io::Cursor::new(wire)).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::framing::{
        bulk_in_frame, claim_frame, control_frame, set_config_frame, start_frame,
        status::OK as ST_OK,
    };

    #[test]
    fn claim_event_has_device_descriptor() {
        let ev = MockBox::claim_event();
        assert_eq!(ev.len(), 36);
        let r = framing::parse_reply(&mut std::io::Cursor::new(ev)).unwrap();
        assert_eq!(r.status, ST_OK);
        assert_eq!(r.device_descriptor().unwrap(), DEVICE_DESC);
    }

    #[test]
    fn claim_roundtrip() {
        let mut server = MockBox::new();
        let r = server.roundtrip(&claim_frame()).expect("claim reply");
        assert_eq!(r.status, ST_OK);
        assert_eq!(r.device_descriptor(), Some(DEVICE_DESC.as_slice()));
    }

    #[test]
    fn start_is_ok() {
        let mut server = MockBox::new();
        let r = server.roundtrip(&start_frame(7)).expect("start reply");
        assert!(r.ok());
    }

    #[test]
    fn set_config_is_ok() {
        let mut server = MockBox::new();
        let r = server
            .roundtrip(&set_config_frame(5, 1))
            .expect("set_config reply");
        assert!(r.ok());
    }

    #[test]
    fn control_get_descriptor_returns_18_bytes() {
        let mut server = MockBox::new();
        let r = server
            .roundtrip(&control_frame(1, 0x80, 0x06, 0x0100, 0, 18, &[]))
            .expect("ctrl");
        assert_eq!(r.payload.len(), 18);
        assert_eq!(r.payload[0], DEVICE_DESC[0]);
        assert_eq!(server.control_replies, 1);
    }

    #[test]
    fn control_other_returns_empty() {
        let mut server = MockBox::new();
        let r = server
            .roundtrip(&control_frame(2, 0x00, 0x09, 0x0100, 0, 0, &[]))
            .expect("ctrl");
        assert!(r.payload.is_empty());
        assert_eq!(server.control_replies, 1);
    }

    #[test]
    fn bulk_in_returns_data() {
        let mut server = MockBox::new();
        let r = server
            .roundtrip(&bulk_in_frame(9, 0x01, 0x2000))
            .expect("bulk in");
        assert!(!r.payload.is_empty());
        assert_eq!(server.bulk_in_replies, 1);
    }

    #[test]
    fn unknown_opcode_returns_none() {
        let mut server = MockBox::new();
        let req = [0x09, 0x00, 0x00, 0x77, 0x00, 0x00, 0x00, 0x00];
        assert!(server.handle(&req).is_none());
    }
}
