//! Linux vhci_hcd attach/detach sysfs line formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttachLine {
    pub vid: u16,
    pub pid: u16,
    pub bcd_device: u16,
    pub device_class: u8,
    pub device_subclass: u8,
    pub device_protocol: u8,
}

impl AttachLine {
    pub const fn new(
        vid: u16,
        pid: u16,
        bcd_device: u16,
        device_class: u8,
        device_subclass: u8,
        device_protocol: u8,
    ) -> Self {
        Self {
            vid,
            pid,
            bcd_device,
            device_class,
            device_subclass,
            device_protocol,
        }
    }

    /// The exact bytes `vhci_hcd.0/attach` expects.
    pub fn to_line(&self) -> String {
        format!(
            "0x{:04x}:0x{:04x}:0x{:04x}:0x{:02x}:0x{:02x}:0x{:02x}",
            self.vid,
            self.pid,
            self.bcd_device,
            self.device_class,
            self.device_subclass,
            self.device_protocol,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attaches_canon_field_tested() {
        let l = AttachLine::new(0x04a9, 0x1904, 0x0382, 0xff, 0x50, 0x00);
        assert_eq!(l.to_line(), "0x04a9:0x1904:0x0382:0xff:0x50:0x00");
    }

    #[test]
    fn zero_values_pad_to_width() {
        // idVendor 0 still prints 4 hex digits; class bytes 2 digits
        let l = AttachLine::new(0x0001, 0x0002, 0x0003, 0x00, 0x00, 0x00);
        assert_eq!(l.to_line(), "0x0001:0x0002:0x0003:0x00:0x00:0x00");
    }

    #[test]
    fn is_6_colons_5_and() {
        // a valid attach line has 6 fields separated by 5 colons
        let l = AttachLine::new(0x04a9, 0x1904, 0x0382, 0xff, 0x50, 0x00);
        let s = l.to_line();
        assert_eq!(s.matches(':').count(), 5);
        assert_eq!(s.split(':').count(), 6);
    }
}
