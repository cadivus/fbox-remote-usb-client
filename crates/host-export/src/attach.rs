//! The DeviceAttacher abstraction: attach, detach, and node reporting.
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use crate::helper_protocol::{HelperClient, HelperError};
use crate::vhci::UsbSpeed;

/// USB identity and transport values needed for host attachment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Device {
    pub vid: u16,
    pub pid: u16,
    pub bcd_device: u16,
    pub device_class: u8,
    pub device_subclass: u8,
    pub device_protocol: u8,
    /// USB/IP device identifier: `(busnum << 16) | devnum`.
    pub devid: u32,
    /// Advertised USB speed.
    pub speed: UsbSpeed,
}

/// Successful host attachment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attachment {
    /// `vhci_hcd` port selected by helper.
    pub port: u32,
    pub devid: u32,
    pub speed: UsbSpeed,
}

/// OS-specific attach/detach boundary.
pub trait DeviceAttacher {
    /// Attach connected USB/IP socket as local USB device.
    fn attach(&mut self, socket: &UnixStream, device: &Device)
        -> Result<Attachment, AttacherError>;

    /// Detach previously attached device.
    fn detach(&mut self, attachment: &Attachment) -> Result<(), AttacherError>;
}

/// Attach/detach error.
#[derive(Debug)]
pub enum AttacherError {
    /// Privileged helper IPC failed.
    Helper(HelperError),
    /// `/sys` operation failed inside helper.
    Sysfs(String),
    /// Socket or local I/O failed.
    Io(String),
    /// Request values were invalid.
    Invalid(String),
}

impl std::fmt::Display for AttacherError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Helper(error) => write!(f, "privileged helper: {error}"),
            Self::Sysfs(message) => write!(f, "vhci sysfs: {message}"),
            Self::Io(message) => write!(f, "host attach I/O: {message}"),
            Self::Invalid(message) => write!(f, "invalid host attachment: {message}"),
        }
    }
}

impl std::error::Error for AttacherError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Helper(error) => Some(error),
            _ => None,
        }
    }
}

impl From<HelperError> for AttacherError {
    fn from(value: HelperError) -> Self {
        Self::Helper(value)
    }
}

/// Attach through fixed, owner-only privileged helper socket.
pub struct PrivHelperAttacher {
    socket_path: PathBuf,
}

impl PrivHelperAttacher {
    /// Construct attacher for current user's runtime directory.
    pub fn new() -> Result<Self, AttacherError> {
        let path = helper_socket_path()?;
        Ok(Self { socket_path: path })
    }

    /// Construct attacher with explicit path after strict validation.
    pub fn with_path(path: impl AsRef<Path>) -> Result<Self, AttacherError> {
        let path = path.as_ref();
        let expected = helper_socket_path()?;
        if path != expected {
            return Err(AttacherError::Invalid(format!(
                "helper socket must be {}",
                expected.display()
            )));
        }
        Ok(Self {
            socket_path: path.to_path_buf(),
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

/// Fixed privileged-helper socket path for current real user.
pub fn helper_socket_path() -> Result<PathBuf, AttacherError> {
    let uid = unsafe { libc::getuid() };
    if uid == 0 {
        return Err(AttacherError::Invalid(
            "helper socket must be selected for non-root user".to_string(),
        ));
    }
    Ok(PathBuf::from(format!("/run/user/{uid}/fbox-usb-priv.sock")))
}

impl DeviceAttacher for PrivHelperAttacher {
    fn attach(
        &mut self,
        socket: &UnixStream,
        device: &Device,
    ) -> Result<Attachment, AttacherError> {
        let client = HelperClient::connect(&self.socket_path)?;
        let port = client.attach(socket, device.devid, device.speed.as_u32())?;
        Ok(Attachment {
            port,
            devid: device.devid,
            speed: device.speed,
        })
    }

    fn detach(&mut self, attachment: &Attachment) -> Result<(), AttacherError> {
        let client = HelperClient::connect(&self.socket_path)?;
        client.detach(attachment.port)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_carries_usbip_identity() {
        let device = Device {
            vid: 0x04a9,
            pid: 0x1904,
            bcd_device: 0x0382,
            device_class: 0xff,
            device_subclass: 0x50,
            device_protocol: 0,
            devid: 0x0001_0002,
            speed: UsbSpeed::High,
        };
        assert_eq!(device.devid, 0x0001_0002);
        assert_eq!(device.speed.as_u32(), 3);
    }

    #[test]
    fn helper_path_is_owner_specific() {
        if unsafe { libc::getuid() } == 0 {
            return;
        }
        let path = helper_socket_path().expect("path");
        let uid = unsafe { libc::getuid() };
        assert_eq!(
            path,
            PathBuf::from(format!("/run/user/{uid}/fbox-usb-priv.sock"))
        );
    }

    #[test]
    fn explicit_helper_path_must_match_fixed_path() {
        if unsafe { libc::getuid() } == 0 {
            return;
        }
        assert!(PrivHelperAttacher::with_path("/tmp/other.sock").is_err());
    }

    #[test]
    fn error_display_is_readable() {
        assert!(AttacherError::Sysfs("no permission".into())
            .to_string()
            .contains("permission"));
        assert!(AttacherError::Invalid("bad port".into())
            .to_string()
            .contains("port"));
    }
}
