//! The DeviceAttacher abstraction: attach, detach, and node reporting.
use crate::vhci::AttachLine;

/// A device that can be (dis)attached to the host, expressed as the identity the
/// kernel `vhci` `attach_store` line consumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Device {
    pub vid: u16,
    pub pid: u16,
    pub bcd_device: u16,
    pub device_class: u8,
    pub device_subclass: u8,
    pub device_protocol: u8,
    /// The index assigned by `vhci` after a successful attach (`vhci_hcd.0`
    /// device index), used to target `detach_store`.
    pub vdev_index: u32,
}

impl Device {
    /// The `vhci_hcd.0/attach` line this device describes.
    pub fn attach_line(&self) -> AttachLine {
        AttachLine {
            vid: self.vid,
            pid: self.pid,
            bcd_device: self.bcd_device,
            device_class: self.device_class,
            device_subclass: self.device_subclass,
            device_protocol: self.device_protocol,
        }
    }
}

/// An attachment backend: bind an `attach_store` line to `vhci`, return the
/// device index, then detach it by index.
pub trait DeviceAttacher {
    /// `vhci_hcd.0/attach` — fabricate the `usb_device`.
    fn attach(&mut self, line: &AttachLine) -> Result<u32, AttacherError>;
    /// `vhci_hcd.0/detach` — tear it down by index.
    fn detach(&mut self, vdev_index: u32) -> Result<(), AttacherError>;
}

/// Attach/detach errors (no external error crate).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttacherError {
    /// `/sys` not reachable (module missing, not root, no permission).
    Sysfs(String),
    /// A write to `attach_store`/`detach_store` failed.
    Io(String),
    /// Attach line accepted but no device index could be read back.
    NoIndex,
}

impl std::fmt::Display for AttacherError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AttacherError::Sysfs(s) => write!(f, "vhci sysfs: {s}"),
            AttacherError::Io(s) => write!(f, "io: {s}"),
            AttacherError::NoIndex => write!(f, "no vhci device index"),
        }
    }
}
impl std::error::Error for AttacherError {}

// The Linux backend (real `/sys` writes + raw fd passing) lives behind the
// `linux` feature and is exercised in-device; the seam + its data model are
// hermetically testable here.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_carries_its_attach_line() {
        let d = Device {
            vid: 0x04a9,
            pid: 0x1904,
            bcd_device: 0x0382,
            device_class: 0xff,
            device_subclass: 0x50,
            device_protocol: 0x00,
            vdev_index: 0,
        };
        assert_eq!(
            d.attach_line().to_line(),
            "0x04a9:0x1904:0x0382:0xff:0x50:0x00"
        );
        // note: class/sub/proto for this device are ff/50/00
        assert_eq!(d.attach_line().vid, 0x04a9);
    }

    #[test]
    fn attach_line_fields_survive() {
        let d = Device {
            vid: 1,
            pid: 2,
            bcd_device: 0x1234,
            device_class: 3,
            device_subclass: 4,
            device_protocol: 5,
            vdev_index: 9,
        };
        let l = d.attach_line();
        assert_eq!(
            (
                l.vid,
                l.pid,
                l.bcd_device,
                l.device_class,
                l.device_subclass,
                l.device_protocol
            ),
            (1, 2, 0x1234, 3, 4, 5)
        );
    }

    #[test]
    fn error_display_is_readable() {
        assert!(AttacherError::Sysfs("no permission".into())
            .to_string()
            .contains("permission"));
        assert!(AttacherError::NoIndex.to_string().contains("index"));
        assert!(AttacherError::Io("denied".into())
            .to_string()
            .contains("denied"));
    }
}
