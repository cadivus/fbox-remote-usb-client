//! Linux vhci_hcd sysfs implementation of device attachment.
use std::fs;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use crate::attach::{AttacherError, Attachment, Device, DeviceAttacher};
use crate::vhci::{AttachLine, DetachLine, UsbSpeed};

/// HCD controller index used by helper.
pub const DEFAULT_HCD_INDEX: u32 = 0;

/// Base sysfs directory for one vhci controller.
pub fn vhci_base(hcd: u32) -> PathBuf {
    PathBuf::from(format!("/sys/devices/platform/vhci_hcd.{hcd}"))
}

/// `attach_store` node for one vhci controller.
pub fn attach_node(hcd: u32) -> PathBuf {
    vhci_base(hcd).join("attach")
}

/// `detach_store` node for one vhci controller.
pub fn detach_node(hcd: u32) -> PathBuf {
    vhci_base(hcd).join("detach")
}

/// `status` node for one vhci controller.
pub fn status_node(hcd: u32) -> PathBuf {
    vhci_base(hcd).join("status")
}

/// Direct `vhci_hcd` attacher for systems whose udev rules grant user access
/// to attach/detach sysfs nodes.
pub struct DirectVhciAttacher {
    hcd: u32,
}

impl DirectVhciAttacher {
    pub fn new(hcd: u32) -> Self {
        Self { hcd }
    }

    pub fn hcd(&self) -> u32 {
        self.hcd
    }
}

impl DeviceAttacher for DirectVhciAttacher {
    fn attach(
        &mut self,
        socket: &UnixStream,
        device: &Device,
    ) -> Result<Attachment, AttacherError> {
        let status = fs::read_to_string(status_node(self.hcd))
            .map_err(|error| AttacherError::Sysfs(error.to_string()))?;
        let port = first_free_port(&status, device.speed)
            .ok_or_else(|| AttacherError::Sysfs("no free vhci port".to_string()))?;
        let line = AttachLine::new(port, socket.as_raw_fd(), device.devid, device.speed);
        fs::write(attach_node(self.hcd), line.to_line().as_bytes())
            .map_err(|error| AttacherError::Sysfs(error.to_string()))?;
        Ok(Attachment {
            port,
            devid: device.devid,
            speed: device.speed,
        })
    }

    fn detach(&mut self, attachment: &Attachment) -> Result<(), AttacherError> {
        let line = DetachLine::new(attachment.port);
        fs::write(detach_node(self.hcd), line.to_line().as_bytes())
            .map_err(|error| AttacherError::Sysfs(error.to_string()))?;
        Ok(())
    }
}

/// Parse first free high-speed port from `vhci_hcd` status text.
///
/// Format used by Linux `status`:
/// ```text
/// <controller-name> <port> <bus> <device> <status> ...
/// ```
/// A free high-speed row has status `00000000`.
pub fn first_free_high_speed_port(status: &str) -> Option<u32> {
    first_free_port_with_prefix(status, "hs")
}

/// Parse first free port for requested USB speed.
pub fn first_free_port(status: &str, speed: UsbSpeed) -> Option<u32> {
    let prefix = match speed {
        UsbSpeed::Super | UsbSpeed::SuperPlus => "ss",
        _ => "hs",
    };
    first_free_port_with_prefix(status, prefix)
}

fn first_free_port_with_prefix(status: &str, prefix: &str) -> Option<u32> {
    status.lines().skip(1).find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() >= 7 && fields[0] == prefix && fields[4] == "00000000" {
            fields[1].parse().ok()
        } else {
            None
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attach_detach_node_paths() {
        assert_eq!(
            attach_node(0),
            PathBuf::from("/sys/devices/platform/vhci_hcd.0/attach")
        );
        assert_eq!(
            detach_node(0),
            PathBuf::from("/sys/devices/platform/vhci_hcd.0/detach")
        );
        assert_eq!(
            status_node(2),
            PathBuf::from("/sys/devices/platform/vhci_hcd.2/status")
        );
    }

    #[test]
    fn status_finds_free_high_speed_port() {
        let status = "controller  port  bus  dev  status  ...\n\
                      hs  0  1  2  00000000  00000000  x\n\
                      hs  1  1  3  00000001  00000000  y\n\
                      ss  2  1  4  00000000  00000000  z\n";
        assert_eq!(first_free_high_speed_port(status), Some(0));
    }

    #[test]
    fn status_finds_super_speed_port() {
        let status = "controller  port  bus  dev  status  ...\n\
                      hs  0  1  2  00000000  00000000  x\n\
                      ss  2  1  4  00000000  00000000  z\n";
        assert_eq!(
            first_free_port(status, crate::vhci::UsbSpeed::Super),
            Some(2)
        );
    }

    #[test]
    fn status_reports_no_free_port() {
        let status = "controller  port  bus  dev  status  ...\n\
                      hs  0  1  2  00000001  00000000  x\n";
        assert_eq!(first_free_high_speed_port(status), None);
    }
}
