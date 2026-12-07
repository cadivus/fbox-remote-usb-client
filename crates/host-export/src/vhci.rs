//! Linux vhci_hcd attach/detach sysfs line formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbSpeed {
    Low,
    Full,
    High,
    Wireless,
    Super,
    SuperPlus,
}

impl UsbSpeed {
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::Low => 1,
            Self::Full => 2,
            Self::High => 3,
            Self::Wireless => 4,
            Self::Super => 5,
            Self::SuperPlus => 6,
        }
    }

    pub fn from_u32(value: u32) -> Option<Self> {
        match value {
            1 => Some(Self::Low),
            2 => Some(Self::Full),
            3 => Some(Self::High),
            4 => Some(Self::Wireless),
            5 => Some(Self::Super),
            6 => Some(Self::SuperPlus),
            _ => None,
        }
    }
}

/// Exact `vhci_hcd` attach sysfs payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttachLine {
    pub port: u32,
    pub socket_fd: i32,
    pub devid: u32,
    pub speed: u32,
}

impl AttachLine {
    pub fn new(port: u32, socket_fd: i32, devid: u32, speed: UsbSpeed) -> Self {
        Self {
            port,
            socket_fd,
            devid,
            speed: speed.as_u32(),
        }
    }

    pub fn to_line(&self) -> String {
        format!(
            "{} {} {} {}",
            self.port, self.socket_fd, self.devid, self.speed
        )
    }
}

/// Exact `vhci_hcd` detach sysfs payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DetachLine {
    pub port: u32,
}

impl DetachLine {
    pub fn new(port: u32) -> Self {
        Self { port }
    }

    pub fn to_line(&self) -> String {
        self.port.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attach_line_uses_linux_fd_format() {
        let line = AttachLine::new(4, 17, 0x0001_0002, UsbSpeed::High);
        assert_eq!(line.to_line(), "4 17 65538 3");
    }

    #[test]
    fn detach_line_contains_only_port() {
        assert_eq!(DetachLine::new(4).to_line(), "4");
    }

    #[test]
    fn speed_values_match_linux_usb_speed_enum() {
        assert_eq!(UsbSpeed::Low.as_u32(), 1);
        assert_eq!(UsbSpeed::Full.as_u32(), 2);
        assert_eq!(UsbSpeed::High.as_u32(), 3);
        assert_eq!(UsbSpeed::Wireless.as_u32(), 4);
        assert_eq!(UsbSpeed::Super.as_u32(), 5);
        assert_eq!(UsbSpeed::SuperPlus.as_u32(), 6);
        assert_eq!(UsbSpeed::from_u32(3), Some(UsbSpeed::High));
        assert_eq!(UsbSpeed::from_u32(0), None);
        assert_eq!(UsbSpeed::from_u32(7), None);
    }
}
