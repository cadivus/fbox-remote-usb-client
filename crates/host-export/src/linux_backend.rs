//! Linux vhci_hcd sysfs implementation of device attachment.
pub fn attach_node(hcd: u32) -> String {
    format!("/sys/devices/platform/vhci_hcd.{hcd}/attach")
}

/// The `detach_store` node for `vhci_hcd.{hcd}`.
pub fn detach_node(hcd: u32) -> String {
    format!("/sys/devices/platform/vhci_hcd.{hcd}/detach")
}

/// Parse `usbN` → `N`. Non-`usb` names are `None`.
pub fn vdev_index_from_usb_name(name: &str) -> Option<u32> {
    name.strip_prefix("usb").and_then(|s| s.parse().ok())
}

/// The next free `vdev` index: `max(usbN index) + 1`, or `0` for an empty HCD.
pub fn next_vdev_index<'a>(children: impl AsRef<[&'a str]>) -> u32 {
    children
        .as_ref()
        .iter()
        .filter_map(|s| vdev_index_from_usb_name(s))
        .max()
        .map(|m| m + 1)
        .unwrap_or(0)
}

pub fn default_hcd_index() -> u32 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attach_detach_node_paths() {
        assert_eq!(attach_node(0), "/sys/devices/platform/vhci_hcd.0/attach");
        assert_eq!(detach_node(0), "/sys/devices/platform/vhci_hcd.0/detach");
        assert_eq!(attach_node(2), "/sys/devices/platform/vhci_hcd.2/attach");
    }

    #[test]
    fn usb_name_to_index() {
        assert_eq!(vdev_index_from_usb_name("usb5"), Some(5));
        assert_eq!(vdev_index_from_usb_name("usb0"), Some(0));
        assert_eq!(vdev_index_from_usb_name("usb42"), Some(42));
    }

    #[test]
    fn non_usb_name_is_none() {
        assert_eq!(vdev_index_from_usb_name("attach"), None);
        assert_eq!(vdev_index_from_usb_name("detach"), None);
        assert_eq!(vdev_index_from_usb_name("usb"), None);
        assert_eq!(vdev_index_from_usb_name("usb_5"), None);
        assert_eq!(vdev_index_from_usb_name("usbxx"), None);
    }

    #[test]
    fn next_index_is_max_plus_one() {
        assert_eq!(next_vdev_index(["usb5", "usb6"]), 7);
        assert_eq!(next_vdev_index([]), 0);
        assert_eq!(next_vdev_index(["usb42"]), 43);
    }

    #[test]
    fn next_index_ignores_non_usb_children() {
        let children = ["attach", "detach", "driver", "usb3", "usb7"]
            .into_iter()
            .map(|s: &'static str| s)
            .collect::<Vec<&'static str>>();
        assert_eq!(next_vdev_index(&children), 8); // max(3,7)+1
    }

    #[test]
    fn default_hcd_is_zero() {
        assert_eq!(default_hcd_index(), 0);
    }
}

// ── 2. the `linux` backend (gated; requires the `vhci_hcd` module + root) ────

#[cfg(feature = "linux")]
pub mod linux {
    use std::os::fd::RawFd;
    use std::sync::atomic::{AtomicU32, Ordering};

    use crate::attach::{AttacherError, Device, DeviceAttacher};
    use crate::linux_backend::next_vdev_index;
    use crate::vhci::AttachLine;

    /// The `vhci` HCD index we're binding to (`vhci_hcd.{hcd}`), default 0.
    #[derive(Default)]
    pub struct VhciAttacher {
        hcd: AtomicU32,
        next_index: AtomicU32,
    }

    impl VhciAttacher {
        /// New backend on `vhci_hcd.{hcd}`.
        pub fn new(hcd: u32) -> Self {
            Self {
                hcd: AtomicU32::new(hcd),
                next_index: AtomicU32::new(0),
            }
        }

        /// The `attach_store` line for `dev`.
        pub fn attach_line(dev: &Device) -> String {
            dev.attach_line().to_line()
        }

        /// The `attach_store` node for this HCD.
        fn attach_path(&self) -> String {
            format!(
                "/sys/devices/platform/vhci_hcd.{}/attach",
                self.hcd.load(Ordering::Relaxed)
            )
        }

        /// The `detach_store` node for this HCD.
        fn detach_path(&self) -> String {
            format!(
                "/sys/devices/platform/vhci_hcd.{}/detach",
                self.hcd.load(Ordering::Relaxed)
            )
        }

        /// Create a UNIX `socketpair`; the second end is what we hand to
        /// `vhci` via `SCM_RIGHTS`. Both `CloExec` + `NonBlocking`-able.
        pub fn data_socketpair() -> Result<(RawFd, RawFd), AttacherError> {
            unsafe {
                let mut fds = [0 as RawFd, 0 as RawFd];
                let rc = libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr());
                if rc != 0 {
                    return Err(AttacherError::Io(format!(
                        "socketpair: {}",
                        std::io::Error::last_os_error(),
                    )));
                }
                Ok((fds[0], fds[1]))
            }
        }
        fn usb_children(&self) -> Result<Vec<String>, AttacherError> {
            let path = format!(
                "/sys/devices/platform/vhci_hcd.{}",
                self.hcd.load(Ordering::Relaxed)
            );
            let entries =
                std::fs::read_dir(&path).map_err(|e| AttacherError::Sysfs(e.to_string()))?;
            let mut out = Vec::new();
            for e in entries.flatten() {
                let n = e.file_name();
                let s = n.to_string_lossy();
                out.push(s.into_owned());
            }
            Ok(out)
        }
    }

    // DeviceAttacher: write the `attach_store` line, then compare the
    // `usbN` set before/after; a new max means the attach succeeded.
    #[cfg(feature = "linux")]
    impl DeviceAttacher for VhciAttacher {
        fn attach(&mut self, line: &AttachLine) -> Result<u32, AttacherError> {
            let before = self.usb_children()?;
            let before_max = next_vdev_index(before.iter().map(|s| s.as_str()).collect::<Vec<_>>());

            // Write the `attach_store` line so `vhci` fabricates the device.
            std::fs::write(self.attach_path(), (line.to_line() + "\n").as_bytes())
                .map_err(|e| AttacherError::Io(format!("write {}: {e}", self.attach_path())))?;
            let after = self.usb_children()?;
            let after_max = next_vdev_index(after.iter().map(|s| s.as_str()).collect::<Vec<_>>());
            if after_max == before_max {
                return Err(AttacherError::NoIndex);
            }
            self.next_index.store(after_max, Ordering::SeqCst);
            Ok(after_max)
        }

        fn detach(&mut self, vdev_index: u32) -> Result<(), AttacherError> {
            // `detach_store` "all but this index" = write the index; "all" = 0.
            std::fs::write(
                self.detach_path(),
                (vdev_index.to_string() + "\n").as_bytes(),
            )
            .map_err(|e| AttacherError::Io(format!("write {}: {e}", self.detach_path())))?;
            Ok(())
        }
    }
}
